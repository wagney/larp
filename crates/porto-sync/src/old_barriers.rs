//! Convert N7a barrier records into legacy transition requests (P52).

pub use super::barriers::Access;

/// Numeric value from the public D3D12_RESOURCE_STATES enumeration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LegacyState(u32);

impl LegacyState {
    pub const COMMON: Self = Self(0);
    pub const RENDER_TARGET: Self = Self(0x4);
    pub const UNORDERED_ACCESS: Self = Self(0x8);
    pub const DEPTH_WRITE: Self = Self(0x10);
    pub const DEPTH_READ: Self = Self(0x20);
    pub const SHADER_RESOURCE: Self = Self(0xc0);
    pub const DEPTH_READ_SHADER_RESOURCE: Self = Self(0xe0);
    pub const COPY_DEST: Self = Self(0x400);
    pub const COPY_SOURCE: Self = Self(0x800);
    pub const SHADING_RATE_SOURCE: Self = Self(0x0100_0000);

    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Numeric flags from the public D3D12_RESOURCE_FLAGS enumeration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureFlags(pub u32);

impl TextureFlags {
    pub const ALLOW_RENDER_TARGET: Self = Self(0x1);
    pub const ALLOW_DEPTH_STENCIL: Self = Self(0x2);
    pub const ALLOW_UNORDERED_ACCESS: Self = Self(0x4);
    pub const DENY_SHADER_RESOURCE: Self = Self(0x8);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subresources {
    All,
    Index(u32),
    /// The enhanced range form. Zero mips makes `first_mip` a flat index.
    Range {
        first_mip: u32,
        mip_count: u32,
        first_layer: u32,
        layer_count: u32,
        first_plane: u32,
        plane_count: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    Texture {
        access_before: Access,
        access_after: Access,
        /// A tracked state takes precedence. When omitted, a declared access must describe the real state.
        /// The caller splits any range whose subresources have different physical states.
        actual_before: Option<LegacyState>,
        flags: TextureFlags,
        subresources: Subresources,
    },
    Buffer,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Barrier {
    Transition {
        before: LegacyState,
        after: LegacyState,
        subresources: Subresources,
    },
    /// Requests ordering in N7a. The emitter must satisfy this dependency or fall back.
    /// Only unordered access can use a legacy UAV barrier. Other writes require fallback.
    OrderTextureWrites {
        state: LegacyState,
        subresources: Subresources,
    },
    GlobalBuffer,
}

/// Reasons the caller can report when sending a list to the fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    UnknownRecord,
    UnsupportedAccess(u32),
    BufferAccessOnTexture(u32),
    MissingActualState,
    IncompatibleFlags(LegacyState),
    InvalidSubresources,
}

pub fn convert(record: Record) -> Result<Option<Barrier>, Refusal> {
    let Record::Texture {
        access_before,
        access_after,
        actual_before,
        flags,
        subresources,
    } = record
    else {
        return match record {
            Record::Buffer => Ok(Some(Barrier::GlobalBuffer)),
            _ => Err(Refusal::UnknownRecord),
        };
    };

    let before = texture_state(access_before)?;
    let Some(after) = texture_state(access_after)? else {
        return Ok(None);
    };
    let before = actual_before
        .or(before)
        .ok_or(Refusal::MissingActualState)?;
    for state in [before, after] {
        if !flags.permits(state) {
            return Err(Refusal::IncompatibleFlags(state));
        }
    }
    let subresources = subresources.normalize()?;

    if before != after {
        return Ok(Some(Barrier::Transition {
            before,
            after,
            subresources,
        }));
    }
    let writes = LegacyState::RENDER_TARGET.0
        | LegacyState::UNORDERED_ACCESS.0
        | LegacyState::DEPTH_WRITE.0
        | LegacyState::COPY_DEST.0;
    Ok(
        (after.0 & writes != 0).then_some(Barrier::OrderTextureWrites {
            state: after,
            subresources,
        }),
    )
}

impl Subresources {
    fn normalize(self) -> Result<Self, Refusal> {
        let index = match self {
            Self::All => return Ok(Self::All),
            Self::Index(index)
            | Self::Range {
                first_mip: index,
                mip_count: 0,
                ..
            } => index,
            Self::Range {
                first_mip,
                mip_count,
                first_layer,
                layer_count,
                first_plane,
                plane_count,
            } => {
                for (first, count) in [
                    (first_mip, mip_count),
                    (first_layer, layer_count),
                    (first_plane, plane_count),
                ] {
                    if count == 0 || first.checked_add(count - 1).is_none() {
                        return Err(Refusal::InvalidSubresources);
                    }
                }
                return Ok(self);
            }
        };

        Ok(match index {
            u32::MAX => Self::All,
            _ => Self::Index(index),
        })
    }
}

impl TextureFlags {
    fn permits(self, state: LegacyState) -> bool {
        for (access, flag) in [
            (LegacyState::RENDER_TARGET, Self::ALLOW_RENDER_TARGET),
            (LegacyState::DEPTH_WRITE, Self::ALLOW_DEPTH_STENCIL),
            (LegacyState::DEPTH_READ, Self::ALLOW_DEPTH_STENCIL),
            (LegacyState::UNORDERED_ACCESS, Self::ALLOW_UNORDERED_ACCESS),
        ] {
            if state.0 & access.0 != 0 && self.0 & flag.0 == 0 {
                return false;
            }
        }
        state.0 & LegacyState::SHADER_RESOURCE.0 == 0 || self.0 & Self::DENY_SHADER_RESOURCE.0 == 0
    }
}

/// A no-access record keeps the physical state. Only the caller can supply that state.
fn texture_state(access: Access) -> Result<Option<LegacyState>, Refusal> {
    const DEPTH_SHADER_READ: Access =
        Access(Access::DEPTH_STENCIL_READ.0 | Access::SHADER_RESOURCE.0);
    const INDEX_SHADER_READ: Access = Access(Access::INDEX_BUFFER.0 | Access::SHADER_RESOURCE.0);
    const VERTEX_SHADER_READ: Access = Access(Access::VERTEX_BUFFER.0 | Access::SHADER_RESOURCE.0);

    let state = match access {
        Access::SHADER_RESOURCE => LegacyState::SHADER_RESOURCE,
        DEPTH_SHADER_READ => LegacyState::DEPTH_READ_SHADER_RESOURCE,
        Access::UNORDERED_ACCESS => LegacyState::UNORDERED_ACCESS,
        Access::RENDER_TARGET => LegacyState::RENDER_TARGET,
        Access::DEPTH_STENCIL_WRITE => LegacyState::DEPTH_WRITE,
        Access::DEPTH_STENCIL_READ => LegacyState::DEPTH_READ,
        Access::COPY_SOURCE => LegacyState::COPY_SOURCE,
        Access::COPY_DEST => LegacyState::COPY_DEST,
        Access::SHADING_RATE_SOURCE => LegacyState::SHADING_RATE_SOURCE,
        Access::NO_ACCESS => return Ok(None),
        Access::INDIRECT_ARGUMENT
        | Access::CONSTANT_BUFFER
        | Access::INDEX_BUFFER
        | Access::VERTEX_BUFFER
        | INDEX_SHADER_READ
        | VERTEX_SHADER_READ => return Err(Refusal::BufferAccessOnTexture(access.0)),
        other => return Err(Refusal::UnsupportedAccess(other.0)),
    };
    Ok(Some(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_render_target_to_shader_read_on_exact_subresources() {
        let range = Subresources::Range {
            first_mip: 2,
            mip_count: 1,
            first_layer: 3,
            layer_count: 2,
            first_plane: 0,
            plane_count: 1,
        };
        let result = convert(Record::Texture {
            access_before: Access(0x8),
            access_after: Access(0x80),
            actual_before: None,
            flags: TextureFlags::ALLOW_RENDER_TARGET,
            subresources: range,
        });
        assert_eq!(
            result,
            Ok(Some(Barrier::Transition {
                before: LegacyState(0x4),
                after: LegacyState(0xc0),
                subresources: range,
            }))
        );
    }

    #[test]
    fn accepts_the_zero_mip_single_index_form() {
        let record = Record::Texture {
            access_before: Access(0x800),
            access_after: Access(0x400),
            actual_before: None,
            flags: TextureFlags(0),
            subresources: Subresources::Range {
                first_mip: 17,
                mip_count: 0,
                first_layer: 0,
                layer_count: 0,
                first_plane: 0,
                plane_count: 0,
            },
        };
        assert_eq!(
            convert(record),
            Ok(Some(Barrier::Transition {
                before: LegacyState::COPY_SOURCE,
                after: LegacyState::COPY_DEST,
                subresources: Subresources::Index(17),
            }))
        );
    }

    #[test]
    fn preserves_explicit_indices_and_decodes_the_all_subresources_sentinel() {
        for (input, expected) in [
            (Subresources::Index(21), Subresources::Index(21)),
            (Subresources::Index(u32::MAX), Subresources::All),
            (
                Subresources::Range {
                    first_mip: u32::MAX,
                    mip_count: 0,
                    first_layer: u32::MAX,
                    layer_count: 7,
                    first_plane: u32::MAX,
                    plane_count: 7,
                },
                Subresources::All,
            ),
        ] {
            assert_eq!(
                convert(Record::Texture {
                    access_before: Access::COPY_SOURCE,
                    access_after: Access::COPY_DEST,
                    actual_before: None,
                    flags: TextureFlags(0),
                    subresources: input,
                }),
                Ok(Some(Barrier::Transition {
                    before: LegacyState::COPY_SOURCE,
                    after: LegacyState::COPY_DEST,
                    subresources: expected,
                }))
            );
        }
    }

    fn texture(access_before: Access, access_after: Access, flags: u32) -> Record {
        Record::Texture {
            access_before,
            access_after,
            actual_before: None,
            flags: TextureFlags(flags),
            subresources: Subresources::All,
        }
    }

    fn with_actual_before(mut record: Record, state: LegacyState) -> Record {
        let Record::Texture { actual_before, .. } = &mut record else {
            unreachable!("the test only supplies a texture record");
        };
        *actual_before = Some(state);
        record
    }

    #[test]
    fn every_e4_texture_row_has_an_independent_legacy_expectation() {
        // Source labels identify E4 rows. Inputs and expectations are the
        // public enhanced access and legacy state numbers, respectively.
        let rows = [
            ("01", 0x80, 0, Some(0xc0)),
            ("02 m=0", 0x80, 0, Some(0xc0)),
            ("02 m=1", 0x80, 0, Some(0xc0)),
            ("05", 0x10, 4, Some(0x8)),
            ("0e/1d", 0x8, 1, Some(0x4)),
            ("0f/1e", 0x20, 2, Some(0x10)),
            ("10", 0x40, 2, Some(0x20)),
            ("11 m=0", 0x40, 2, Some(0x20)),
            ("11 m=1", 0x20, 2, Some(0x10)),
            ("12 m=0", 0x20, 2, Some(0x10)),
            ("12 m=1", 0x40, 2, Some(0x20)),
            ("13", 0xc0, 2, Some(0xe0)),
            ("14/20 m=0", 0xc0, 2, Some(0xe0)),
            ("14/20 m=1", 0x20, 2, Some(0x10)),
            ("15/21 m=0", 0x20, 2, Some(0x10)),
            ("15/21 m=1", 0xc0, 2, Some(0xe0)),
            ("16", 0x8000_0000, 0, None),
            ("17", 0x1_0000, 0, Some(0x0100_0000)),
            ("18/1a", 0x800, 0, Some(0x800)),
            ("19/1b", 0x400, 0, Some(0x400)),
            ("1c", 0x8000_0000, 0, None),
        ];
        for (row, access, flags, expected) in rows {
            assert_eq!(
                convert(with_actual_before(
                    texture(Access(0x8000_0000), Access(access), flags),
                    LegacyState::COMMON,
                )),
                Ok(expected.map(|bits| Barrier::Transition {
                    before: LegacyState(0),
                    after: LegacyState(bits),
                    subresources: Subresources::All,
                })),
                "E4 destination row {row}"
            );
            if let Some(bits) = expected {
                assert_eq!(
                    convert(texture(Access(access), Access(0x800), flags)),
                    Ok((bits != 0x800).then_some(Barrier::Transition {
                        before: LegacyState(bits),
                        after: LegacyState(0x800),
                        subresources: Subresources::All,
                    })),
                    "E4 source row {row}"
                );
            }
        }
    }

    #[test]
    fn known_buffer_records_request_one_global_barrier() {
        assert_eq!(convert(Record::Buffer), Ok(Some(Barrier::GlobalBuffer)));
        for value in [0x200, 0x2, 0x4, 0x1, 0x84, 0x81] {
            assert_eq!(
                convert(texture(Access(0x800), Access(value), 0)),
                Err(Refusal::BufferAccessOnTexture(value))
            );
        }
    }

    #[test]
    fn same_state_writes_order_and_same_state_reads_do_nothing() {
        for (access, flags, bits) in [
            (0x8, 1, 0x4),
            (0x10, 4, 0x8),
            (0x20, 2, 0x10),
            (0x400, 0, 0x400),
        ] {
            assert_eq!(
                convert(texture(Access(access), Access(access), flags)),
                Ok(Some(Barrier::OrderTextureWrites {
                    state: LegacyState(bits),
                    subresources: Subresources::All,
                }))
            );
        }
        assert_eq!(convert(texture(Access(0x80), Access(0x80), 0)), Ok(None));
    }

    #[test]
    fn undefined_has_no_destination_and_requires_a_known_physical_source() {
        let record = texture(Access(0x8000_0000), Access(0x800), 4);
        assert_eq!(
            convert(with_actual_before(record, LegacyState::UNORDERED_ACCESS)),
            Ok(Some(Barrier::Transition {
                before: LegacyState(0x8),
                after: LegacyState(0x800),
                subresources: Subresources::All,
            }))
        );
        assert_eq!(convert(record), Err(Refusal::MissingActualState));
        assert_eq!(
            convert(texture(Access(0x8000_0000), Access(0x8000_0000), 0)),
            Ok(None)
        );
    }

    #[test]
    fn unknown_and_incompatible_records_return_a_reason() {
        assert_eq!(convert(Record::Unknown), Err(Refusal::UnknownRecord));
        assert_eq!(
            convert(texture(Access(0), Access(0x800), 0)),
            Err(Refusal::UnsupportedAccess(0))
        );
        assert_eq!(
            convert(texture(Access(0x800), Access(0x1_0001), 0)),
            Err(Refusal::UnsupportedAccess(0x1_0001))
        );
        for (value, flags, bits) in [
            (0x8, 0, 0x4),
            (0x10, 0, 0x8),
            (0x40, 0, 0x20),
            (0x20, 0, 0x10),
            (0x80, 8, 0xc0),
            (0xc0, 10, 0xe0),
        ] {
            assert_eq!(
                convert(texture(Access(0x800), Access(value), flags)),
                Err(Refusal::IncompatibleFlags(LegacyState(bits)))
            );
            assert_eq!(
                convert(texture(Access(value), Access(0x800), flags)),
                Err(Refusal::IncompatibleFlags(LegacyState(bits)))
            );
        }
    }

    #[test]
    fn refuses_empty_layers_or_planes_and_overflowing_ranges() {
        for (first_mip, mip_count, layer_count, plane_count) in
            [(0, 1, 0, 1), (0, 1, 1, 0), (u32::MAX, 2, 1, 1)]
        {
            assert_eq!(
                convert(Record::Texture {
                    access_before: Access(0x800),
                    access_after: Access(0x400),
                    actual_before: None,
                    flags: TextureFlags(0),
                    subresources: Subresources::Range {
                        first_mip,
                        mip_count,
                        first_layer: 0,
                        layer_count,
                        first_plane: 0,
                        plane_count,
                    },
                }),
                Err(Refusal::InvalidSubresources)
            );
        }
    }

    #[test]
    fn a_known_physical_state_overrides_the_declared_source() {
        let result = convert(Record::Texture {
            access_before: Access(0x80),
            access_after: Access(0x800),
            actual_before: Some(LegacyState::COPY_DEST),
            flags: TextureFlags::DENY_SHADER_RESOURCE,
            subresources: Subresources::All,
        });
        assert_eq!(
            result,
            Ok(Some(Barrier::Transition {
                before: LegacyState(0x400),
                after: LegacyState(0x800),
                subresources: Subresources::All,
            }))
        );
    }
}
