//! Which texture formats belong to one family, and what a texture must be created as (piece
//! P46, part of N4; porto#543; spec `native-resources` sections 4.4 and 4.5, tier 1).
//!
//! The address map asks its caller for each texture's **family**: the formats that one host
//! resource can show through typed views (one typeless format). This module answers it, from
//! the public format number (the numbers of the D3D12 format list, which the title's views
//! carry), and also says what the resource must be *created as* when views of other formats,
//! unordered access or a shader read of depth are asked for, and which colour twin a depth
//! texture needs when shaders also write it.
//!
//! The **families** are the bench's own (`victory-gpu`, `resource::family`, `DEPTH_FORMATS`),
//! read at `victory-native` `625e8ea`; it is the same table with one change: a number the
//! table does not know is **refused**, never put in a family. A family is named by its
//! typeless format, or by the format itself when it has none.
//!
//! **What a texture is created as follows the spec (section 4.4), not the bench, where the
//! two differ:** a colour texture written by shaders is typeless for every format that has a
//! typeless form (the bench does it for sRGB only); a depth texture that shaders write is
//! typeless, like one they read (the bench makes every depth texture not denied shader access
//! typeless). A depth texture with more than one sample gets no colour twin, as in the bench
//! (D3D12 has no unordered access on multisampled textures).
//!
//! What this does not decide: the console's own format numbers (the caller maps them to the
//! public numbers first), and any creation of resources.

/// A number that is not one of the known texture formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownFormat(pub u32);

impl std::fmt::Display for UnknownFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "format number {} is not a known texture format", self.0)
    }
}

impl std::error::Error for UnknownFormat {}

/// The known texture formats: the numbers 1 to 99 of the public list, and 115. The video
/// formats (100 to 114) and anything above are refused, and so is 0 (no format).
fn is_known(format: u32) -> bool {
    (1..=99).contains(&format) || format == 115
}

/// Typeless families as inclusive ranges of the public list: each starts at the family's
/// typeless format. Formats in no range are their own family.
const FAMILIES: [(u32, u32); 22] = [
    (1, 4),   // 32-bit four channels
    (5, 8),   // 32-bit three channels
    (9, 14),  // 16-bit four channels
    (15, 18), // 32-bit two channels
    (19, 22), // 32-bit float depth with stencil, and the two colour reads of it
    (23, 25), // 10-10-10-2
    (27, 32), // 8-bit four channels, linear and sRGB
    (33, 38), // 16-bit two channels
    (39, 43), // 32-bit one channel, and 32-bit depth
    (44, 47), // 24-bit depth with stencil, and the two colour reads of it
    (48, 52), // 8-bit two channels
    (53, 59), // 16-bit one channel, and 16-bit depth
    (60, 64), // 8-bit one channel
    (70, 72), // BC1, linear and sRGB
    (73, 75), // BC2
    (76, 78), // BC3
    (79, 81), // BC4
    (82, 84), // BC5
    (90, 91), // BGRA 8-bit, linear and sRGB (87 joins it below)
    (92, 93), // BGRX 8-bit, linear and sRGB (88 joins it below)
    (94, 96), // BC6H
    (97, 99), // BC7, linear and sRGB
];

/// The family of a format: its typeless format, or itself if it has none. A number the table
/// does not know is refused.
pub fn family(format: u32) -> Result<u32, UnknownFormat> {
    if !is_known(format) {
        return Err(UnknownFormat(format));
    }
    Ok(match format {
        // BGRA and BGRX have their typed linear forms before their typeless ones.
        87 => 90,
        88 => 92,
        f => FAMILIES
            .iter()
            .find(|&&(first, last)| (first..=last).contains(&f))
            .map_or(f, |&(first, _)| first),
    })
}

/// Depth formats with the typeless format of their family: the 32-bit float with stencil,
/// the 32-bit float, the 24-bit with stencil and the 16-bit.
const DEPTH_FORMATS: [(u32, u32); 4] = [(20, 19), (40, 39), (45, 44), (55, 53)];

/// Whether the format is a depth format (with or without a stencil plane).
pub fn is_depth(format: u32) -> bool {
    DEPTH_FORMATS.iter().any(|&(depth, _)| depth == format)
}

/// Whether a depth format carries a stencil plane.
fn has_stencil(format: u32) -> bool {
    matches!(format, 20 | 45)
}

/// What the title does with a texture, as far as its creation goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Uses {
    /// Shaders read it.
    pub shader_read: bool,
    /// Shaders write it (unordered access).
    pub shader_write: bool,
    /// It is also viewed in another format of its family (a linear and an sRGB form, say).
    pub other_typed_views: bool,
    /// It has more than one sample: no unordered access, so no colour twin.
    pub multisampled: bool,
}

/// The colour twin of a depth texture that shaders also write: D3D12 does not allow depth
/// and unordered access on one resource, so the writes go to a colour texture of the same
/// size with a copy between the two. Formats are the typeless numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Twin {
    /// The twin of the depth plane: the typeless format of its family.
    pub colour: u32,
    /// For a depth format with a stencil plane, the twin of that plane.
    pub stencil: Option<u32>,
}

/// What a texture must be created as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Creation {
    /// The format of the host resource: the family's typeless format when typed views of
    /// another format, unordered access or a shader read of depth are asked for, else the
    /// texture's own format.
    pub create_as: u32,
    /// The colour twin, for a depth texture that shaders also write.
    pub twin: Option<Twin>,
}

/// The typeless format of a depth texture's colour twin (R32 and R16 typeless: the families
/// of the depth formats of one plane), and the 8-bit typeless format of a stencil plane's.
const R32_TYPELESS: u32 = 39;
const R16_TYPELESS: u32 = 53;
const R8_TYPELESS: u32 = 60;

/// What a texture in `format` must be created as, for these uses. An unknown number is refused.
pub fn creation(format: u32, uses: Uses) -> Result<Creation, UnknownFormat> {
    let typeless = family(format)?;
    if is_depth(format) {
        // Depth that shaders read or write is typeless, so that colour views can read it and
        // the twin can copy into it. A depth target that nothing touches keeps its own format.
        let create_as = if uses.shader_read || uses.shader_write || uses.other_typed_views {
            typeless
        } else {
            format
        };
        // Depth and unordered access cannot share one resource: the writes go to a twin.
        let twin = (uses.shader_write && !uses.multisampled).then(|| Twin {
            colour: if typeless == R16_TYPELESS {
                R16_TYPELESS
            } else {
                R32_TYPELESS
            },
            stencil: has_stencil(format).then_some(R8_TYPELESS),
        });
        return Ok(Creation { create_as, twin });
    }
    // A colour texture is typeless when it is written by shaders or viewed in another format
    // of its family. A format that is its own family has nothing to be typeless as.
    let needs_typeless = (uses.shader_write || uses.other_typed_views) && typeless != format;
    Ok(Creation {
        create_as: if needs_typeless { typeless } else { format },
        twin: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address_map::{AddressMap, Insert, Kind, PartnerRule, Shape};
    use porto_types::{GameAddress, GameRange, ResourceId};

    fn fam(format: u32) -> u32 {
        family(format).unwrap()
    }

    #[test]
    fn linear_and_srgb_block_formats_share_a_family_and_the_two_codecs_do_not() {
        // BC1: typeless, linear, sRGB. BC7: the same.
        assert_eq!((fam(70), fam(71), fam(72)), (70, 70, 70));
        assert_eq!((fam(97), fam(98), fam(99)), (97, 97, 97));
        assert_ne!(fam(71), fam(98));
        assert_ne!(fam(72), fam(99));
        // The other block codecs are apart from both.
        let blocks = [
            fam(71),
            fam(74),
            fam(77),
            fam(80),
            fam(83),
            fam(95),
            fam(98),
        ];
        for (i, a) in blocks.iter().enumerate() {
            for b in &blocks[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn a_depth_format_and_the_colour_formats_that_read_it_share_a_family() {
        // 32-bit float depth: R32 typeless, the float, the unsigned and the signed forms.
        for f in [39, 40, 41, 42, 43] {
            assert_eq!(fam(f), 39, "format {f}");
        }
        // 24-bit depth with stencil and its two colour reads.
        for f in [44, 45, 46, 47] {
            assert_eq!(fam(f), 44, "format {f}");
        }
        // 32-bit float depth with stencil and its two colour reads.
        for f in [19, 20, 21, 22] {
            assert_eq!(fam(f), 19, "format {f}");
        }
        // 16-bit depth.
        for f in [53, 54, 55, 56, 57, 58, 59] {
            assert_eq!(fam(f), 53, "format {f}");
        }
        for (depth, typeless) in DEPTH_FORMATS {
            assert!(is_depth(depth) && !is_depth(typeless));
            assert_eq!(fam(depth), typeless);
        }
    }

    #[test]
    fn a_32_bit_integer_and_a_shared_exponent_format_do_not_share_a_family() {
        // R32 unsigned (42) and R9G9B9E5 (67): the packed-light pair of tier 3.
        assert_ne!(fam(42), fam(67));
        assert_eq!(fam(67), 67);
        // A format with no typeless form is its own family, and nothing else joins it.
        for alone in [26, 65, 66, 67, 85, 86, 89, 115] {
            assert_eq!(fam(alone), alone);
        }
        // BGRA and BGRX: the linear form joins the typeless family that follows it.
        assert_eq!((fam(87), fam(90), fam(91)), (90, 90, 90));
        assert_eq!((fam(88), fam(92), fam(93)), (92, 92, 92));
        assert_ne!(fam(87), fam(88));
    }

    #[test]
    fn an_unknown_number_is_refused_never_put_in_a_family() {
        for n in [0, 100, 107, 114, 116, 1000, u32::MAX] {
            assert_eq!(family(n), Err(UnknownFormat(n)));
            assert!(creation(n, Uses::default()).is_err());
        }
        assert!(family(1).is_ok() && family(99).is_ok() && family(115).is_ok());
    }

    #[test]
    fn a_family_is_stable_and_a_known_format() {
        for f in (1..=99).chain([115]) {
            let fa = fam(f);
            assert!(is_known(fa), "format {f} -> {fa}");
            // Asking for the family of a family gives itself.
            assert_eq!(fam(fa), fa);
        }
    }

    #[test]
    fn depth_that_shaders_read_is_typeless_and_depth_that_nothing_reads_is_not() {
        let read = Uses {
            shader_read: true,
            ..Uses::default()
        };
        assert_eq!(
            creation(40, read).unwrap(),
            Creation {
                create_as: 39,
                twin: None
            }
        );
        let target_only = Uses::default();
        assert_eq!(
            creation(40, target_only).unwrap(),
            Creation {
                create_as: 40,
                twin: None
            }
        );
    }

    #[test]
    fn a_depth_texture_that_shaders_also_write_asks_for_a_colour_twin() {
        let both = Uses {
            shader_read: true,
            shader_write: true,
            ..Uses::default()
        };
        // 32-bit float depth: an R32 typeless twin.
        assert_eq!(
            creation(40, both).unwrap(),
            Creation {
                create_as: 39,
                twin: Some(Twin {
                    colour: 39,
                    stencil: None
                })
            }
        );
        // 16-bit depth: an R16 typeless twin.
        assert_eq!(
            creation(55, both).unwrap(),
            Creation {
                create_as: 53,
                twin: Some(Twin {
                    colour: 53,
                    stencil: None
                })
            }
        );
        // With a stencil plane, that plane gets an 8-bit twin too.
        for depth in [20, 45] {
            let twin = creation(depth, both).unwrap().twin.unwrap();
            assert_eq!((twin.colour, twin.stencil), (39, Some(60)));
        }
        // Written but never read as depth: still a twin.
        let write = Uses {
            shader_write: true,
            ..Uses::default()
        };
        // The write alone makes the texture typeless, like a read does.
        assert_eq!(
            creation(40, write).unwrap(),
            Creation {
                create_as: 39,
                twin: Some(Twin {
                    colour: 39,
                    stencil: None
                })
            }
        );
    }

    #[test]
    fn a_multisampled_depth_texture_gets_no_colour_twin() {
        let msaa = Uses {
            shader_write: true,
            multisampled: true,
            ..Uses::default()
        };
        assert_eq!(creation(40, msaa).unwrap().twin, None);
        assert_eq!(creation(45, msaa).unwrap().twin, None);
        // One sample: the twin is there.
        let one = Uses {
            multisampled: false,
            ..msaa
        };
        assert!(creation(40, one).unwrap().twin.is_some());
    }

    #[test]
    fn a_colour_texture_is_typeless_only_when_it_has_to_be() {
        // Plain: its own format.
        assert_eq!(creation(71, Uses::default()).unwrap().create_as, 71);
        // Linear and sRGB views of one texture: the typeless format.
        let both = Uses {
            other_typed_views: true,
            ..Uses::default()
        };
        assert_eq!(creation(71, both).unwrap().create_as, 70);
        assert_eq!(creation(72, both).unwrap().create_as, 70);
        // Written by shaders: typeless, with no twin (only depth needs one).
        let uav = Uses {
            shader_write: true,
            ..Uses::default()
        };
        assert_eq!(
            creation(28, uav).unwrap(),
            Creation {
                create_as: 27,
                twin: None
            }
        );
        // A format with no typeless form stays as it is.
        assert_eq!(creation(67, uav).unwrap().create_as, 67);
        assert_eq!(creation(26, both).unwrap().create_as, 26);
    }

    fn range(start: u64, size: u64) -> GameRange {
        GameRange::new(GameAddress(start), size).unwrap()
    }

    fn texture(format: u32) -> Shape {
        Shape {
            kind: Kind::Texture,
            format,
            family: family(format).unwrap(),
            dimension: 3,
            width: 256,
            height: 256,
            depth: 1,
            levels: 9,
            samples: 1,
        }
    }

    #[test]
    fn the_table_feeds_the_real_address_map() {
        let mut map = AddressMap::new(vec![PartnerRule::Formats(42, 67)]);
        // Tier 1: BC1 linear, then sRGB, over one range: one host resource.
        let owner = match map.insert(range(0x4000, 0x400), ResourceId(1), texture(71)) {
            Insert::New { handle, .. } => handle,
            other => panic!("not new: {other:?}"),
        };
        match map.insert(range(0x4000, 0x400), ResourceId(2), texture(72)) {
            Insert::Shared { owner: o, .. } => assert_eq!(o, owner),
            other => panic!("not shared: {other:?}"),
        }
        // A depth texture and the colour format that reads it: shared as well.
        let depth = match map.insert(range(0x8000, 0x400), ResourceId(3), texture(40)) {
            Insert::New { handle, .. } => handle,
            other => panic!("not new: {other:?}"),
        };
        match map.insert(range(0x8000, 0x400), ResourceId(4), texture(41)) {
            Insert::Shared { owner: o, .. } => assert_eq!(o, depth),
            other => panic!("not shared: {other:?}"),
        }
        // BC1 and BC7 over one range are two families: not shared, the newer replaces.
        let _ = map.insert(range(0xc000, 0x400), ResourceId(5), texture(71));
        assert!(matches!(
            map.insert(range(0xc000, 0x400), ResourceId(6), texture(98)),
            Insert::Replaced { .. }
        ));
        // The packed-light pair is two families, so only the listed partner rule lets them
        // live together; without the rule it is not shared.
        let _ = map.insert(range(0x10000, 0x800), ResourceId(7), texture(42));
        assert!(matches!(
            map.insert(range(0x10000, 0x800), ResourceId(8), texture(67)),
            Insert::Partner { .. }
        ));
        let mut bare = AddressMap::new(Vec::new());
        let _ = bare.insert(range(0x10000, 0x800), ResourceId(7), texture(42));
        assert!(!matches!(
            bare.insert(range(0x10000, 0x800), ResourceId(8), texture(67)),
            Insert::Shared { .. } | Insert::Partner { .. }
        ));
    }
}
