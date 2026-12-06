//! Reserved-resource policy for streamed textures (P45, parts of N4 and N9).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dimension {
    Texture1D,
    Texture2D,
    Texture3D,
}

/// A public DXGI format number, carried without a graphics API dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DxgiFormat(pub u32);

/// The fields of a texture's description needed by the birth rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureDesc {
    pub dimension: Dimension,
    pub format: DxgiFormat,
    pub width: u64,
    pub height: u32,
    /// Volume depth for 3D textures and array size for 1D or 2D textures.
    pub depth_or_array_size: u16,
    pub sample_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileShape {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    NotTiled,
    Tiled(TileShape),
    /// The base level cannot be guaranteed to have independent tiles.
    TiledWithoutIndependentMips(TileShape),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    UnknownFormat(DxgiFormat),
    InvalidDescription,
}

/// Classifies the top mip using the Porto N4/N9 policy for streamed textures.
///
/// A tiny top mip may be wholly packed. The rule therefore treats it as
/// having no independently mappable levels, regardless of the mip count.
/// The returned shape is the standard 64 KiB tile shape for the format, not
/// the adapter's packed tail layout. The caller still handles device support
/// and resource-creation failures.
pub fn decide(texture: TextureDesc, tier: u32) -> Result<Decision, Error> {
    let shapes = standard_shapes(texture.format)?;
    if texture.width == 0
        || texture.height == 0
        || texture.depth_or_array_size == 0
        || texture.sample_count == 0
    {
        return Err(Error::InvalidDescription);
    }
    let Some(shapes) = shapes else {
        return Ok(Decision::NotTiled);
    };

    let (minimum_tier, extent_depth, [mut width, mut height, depth]) = match texture.dimension {
        Dimension::Texture1D => return Ok(Decision::NotTiled),
        Dimension::Texture2D if texture.depth_or_array_size > 1 => (4, 1, shapes.planar),
        Dimension::Texture2D => (2, 1, shapes.planar),
        Dimension::Texture3D => (3, u32::from(texture.depth_or_array_size), shapes.volume),
    };
    if tier < minimum_tier {
        return Ok(Decision::NotTiled);
    }

    match texture.sample_count {
        1 => {}
        4 if texture.dimension == Dimension::Texture2D && shapes.supports_four_samples => {
            width /= 2;
            height /= 2;
        }
        _ => return Ok(Decision::NotTiled),
    }

    let shape = TileShape {
        width,
        height,
        depth,
    };
    if texture.width >= u64::from(width) && texture.height >= height && extent_depth >= depth {
        Ok(Decision::Tiled(shape))
    } else {
        Ok(Decision::TiledWithoutIndependentMips(shape))
    }
}

struct StandardShapes {
    planar: [u32; 3],
    volume: [u32; 3],
    supports_four_samples: bool,
}

/// Standard single-sample tile shapes in texels for 2D and 3D textures.
fn standard_shapes(format: DxgiFormat) -> Result<Option<StandardShapes>, Error> {
    let (planar, volume, supports_four_samples) = match format.0 {
        60..=65 => ([256, 256, 1], [64, 32, 32], true), // 8 bits per texel
        48..=59 | 85..=86 | 115 | 191 => ([256, 128, 1], [32, 32, 32], true), // 16 bits
        23..=43 | 67 | 87..=93 => ([128, 128, 1], [32, 32, 16], true), // 32 bits
        9..=18 => ([128, 64, 1], [32, 16, 16], true),   // 64 bits
        1..=4 => ([64, 64, 1], [16, 16, 16], false),    // 128 bits
        70..=72 | 79..=81 => ([512, 256, 1], [128, 64, 16], false), // BC1 and BC4
        73..=78 | 82..=84 | 94..=99 => ([256, 256, 1], [64, 64, 16], false), // other BC
        // The rule has no single-plane tile geometry for the depth/stencil families.
        // 96-bit, 1-bit, packed, video and sampler-feedback formats also stay untiled.
        5..=8 | 19..=22 | 44..=47 | 66 | 68..=69 | 100..=114 | 130..=132 | 189..=190 => {
            return Ok(None);
        }
        _ => return Err(Error::UnknownFormat(format)),
    };
    Ok(Some(StandardShapes {
        planar,
        volume,
        supports_four_samples,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_an_exact_tile_from_a_level_one_texel_smaller() {
        let mut texture = TextureDesc {
            dimension: Dimension::Texture2D,
            format: DxgiFormat(28), // R8G8B8A8_UNORM
            width: 128,
            height: 128,
            depth_or_array_size: 1,
            sample_count: 1,
        };
        let shape = TileShape {
            width: 128,
            height: 128,
            depth: 1,
        };
        assert_eq!(decide(texture, 2), Ok(Decision::Tiled(shape)));
        texture.width -= 1;
        assert_eq!(
            decide(texture, 2),
            Ok(Decision::TiledWithoutIndependentMips(shape))
        );
    }

    fn streamed_desc(dimension: Dimension, size: u16, format: u32) -> TextureDesc {
        TextureDesc {
            dimension,
            format: DxgiFormat(format),
            width: 1024,
            height: if dimension == Dimension::Texture1D {
                1
            } else {
                1024
            },
            depth_or_array_size: size,
            sample_count: 1,
        }
    }

    #[test]
    fn classifies_each_dimension_and_tier_against_the_porto_policy() {
        use Decision::{NotTiled, Tiled};
        use Dimension::*;

        let plane = Tiled(TileShape {
            width: 128,
            height: 128,
            depth: 1,
        });
        let volume = Tiled(TileShape {
            width: 32,
            height: 32,
            depth: 16,
        });
        let rows = [
            (Texture1D, 1, [NotTiled; 5]),
            (Texture1D, 6, [NotTiled; 5]),
            (Texture2D, 1, [NotTiled, NotTiled, plane, plane, plane]),
            (
                Texture2D,
                6,
                [NotTiled, NotTiled, NotTiled, NotTiled, plane],
            ),
            (
                Texture3D,
                32,
                [NotTiled, NotTiled, NotTiled, volume, volume],
            ),
        ];
        for (dimension, size, expected) in rows {
            let texture = streamed_desc(dimension, size, 28);
            for (tier, outcome) in (0..=4).zip(expected) {
                assert_eq!(
                    decide(texture, tier),
                    Ok(outcome),
                    "{dimension:?}, {size}, tier {tier}"
                );
            }
        }
    }

    #[test]
    fn standard_tile_shapes_match_the_published_texel_extents() {
        // Hand-written extents for a single-sample 64 KiB tile.
        let rows: &[(&[u32], [u32; 3], [u32; 3])] = &[
            (&[60, 61, 65], [256, 256, 1], [64, 32, 32]), // 8 bpp
            (&[48, 59, 85, 86, 115, 191], [256, 128, 1], [32, 32, 32]), // 16 bpp
            (&[23, 28, 43, 67, 87, 93], [128, 128, 1], [32, 32, 16]), // 32 bpp
            (&[9, 10, 18], [128, 64, 1], [32, 16, 16]),   // 64 bpp
            (&[1, 2, 4], [64, 64, 1], [16, 16, 16]),      // 128 bpp
            (&[70, 71, 72, 79, 80, 81], [512, 256, 1], [128, 64, 16]), // BC1/4
            (
                &[73, 74, 76, 77, 82, 83, 94, 95, 97, 98, 99],
                [256, 256, 1],
                [64, 64, 16],
            ), // BC2/3/5/6H/7
        ];
        for &(formats, planar, volume) in rows {
            for &format in formats {
                for (dimension, size, [width, height, depth]) in [
                    (Dimension::Texture2D, 1, planar),
                    (Dimension::Texture2D, 3, planar),
                    (Dimension::Texture3D, 32, volume),
                ] {
                    assert_eq!(
                        decide(streamed_desc(dimension, size, format), 4),
                        Ok(Decision::Tiled(TileShape {
                            width,
                            height,
                            depth
                        })),
                        "DXGI format {format}, {dimension:?}, {size}"
                    );
                }
            }
        }
    }

    #[test]
    fn all_top_mip_axes_have_to_reach_the_tile_shape() {
        let plane = TileShape {
            width: 512,
            height: 256,
            depth: 1,
        };
        let bc1_array = TextureDesc {
            width: 512,
            height: 256,
            ..streamed_desc(Dimension::Texture2D, 6, 71)
        };
        assert_eq!(decide(bc1_array, 4), Ok(Decision::Tiled(plane)));
        assert_eq!(
            decide(
                TextureDesc {
                    height: 252,
                    ..bc1_array
                },
                4
            ),
            Ok(Decision::TiledWithoutIndependentMips(plane))
        );
        assert_eq!(
            decide(
                TextureDesc {
                    width: 516,
                    ..bc1_array
                },
                4
            ),
            Ok(Decision::Tiled(plane))
        );

        let shape = TileShape {
            width: 32,
            height: 32,
            depth: 16,
        };
        let volume = TextureDesc {
            width: 32,
            height: 32,
            ..streamed_desc(Dimension::Texture3D, 16, 28)
        };
        assert_eq!(decide(volume, 3), Ok(Decision::Tiled(shape)));
        assert_eq!(
            decide(
                TextureDesc {
                    depth_or_array_size: 15,
                    ..volume
                },
                3
            ),
            Ok(Decision::TiledWithoutIndependentMips(shape))
        );
    }

    #[test]
    fn known_unsupported_formats_and_sample_counts_remain_untiled() {
        for format in [6, 20, 45, 66, 68, 69, 103, 132, 189, 190] {
            assert_eq!(
                decide(streamed_desc(Dimension::Texture2D, 1, format), 4),
                Ok(Decision::NotTiled),
                "DXGI format {format}"
            );
        }
        let msaa = TextureDesc {
            sample_count: 8,
            ..streamed_desc(Dimension::Texture2D, 1, 28)
        };
        assert_eq!(decide(msaa, 4), Ok(Decision::NotTiled));
    }

    #[test]
    fn unknown_formats_and_empty_descriptions_are_errors() {
        for raw in [0, 116, u32::MAX] {
            let texture = streamed_desc(Dimension::Texture2D, 1, raw);
            assert_eq!(
                decide(texture, 4),
                Err(Error::UnknownFormat(DxgiFormat(raw)))
            );
        }
        let texture = streamed_desc(Dimension::Texture2D, 1, 28);
        for invalid in [
            TextureDesc {
                width: 0,
                ..texture
            },
            TextureDesc {
                height: 0,
                ..texture
            },
            TextureDesc {
                depth_or_array_size: 0,
                ..texture
            },
            TextureDesc {
                sample_count: 0,
                ..texture
            },
        ] {
            assert_eq!(decide(invalid, 4), Err(Error::InvalidDescription));
        }
    }

    #[test]
    fn four_sample_planar_textures_use_the_documented_smaller_tiles() {
        let rows = [(61, 128, 128), (49, 128, 64), (28, 64, 64), (10, 64, 32)];
        for (format, width, height) in rows {
            let texture = TextureDesc {
                width: u64::from(width),
                height,
                sample_count: 4,
                ..streamed_desc(Dimension::Texture2D, 1, format)
            };
            let shape = TileShape {
                width,
                height,
                depth: 1,
            };
            assert_eq!(decide(texture, 2), Ok(Decision::Tiled(shape)));
            assert_eq!(
                decide(
                    TextureDesc {
                        height: height - 1,
                        ..texture
                    },
                    2
                ),
                Ok(Decision::TiledWithoutIndependentMips(shape))
            );
        }
        for (dimension, format) in [
            (Dimension::Texture2D, 2),  // 128 bits per texel
            (Dimension::Texture2D, 71), // block compression
            (Dimension::Texture3D, 28),
        ] {
            let texture = TextureDesc {
                sample_count: 4,
                ..streamed_desc(dimension, 32, format)
            };
            assert_eq!(decide(texture, 4), Ok(Decision::NotTiled));
        }
    }
}
