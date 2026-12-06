//! Texture tile budgets for N9 (P31, porto#511).
//!
//! Every profile, including the 8 GiB baseline, starts from the OS local budget.
//! Profile margins and growth criteria are supplied by the caller so this
//! model makes no assumptions about a particular card or runtime calibration.

/// One texture tile, in bytes.
pub const TILE_BYTES: u64 = 64 * 1024;

/// The current local budget and local reserves, in bytes, from one sampling window.
/// Use `Some(0)` only for a known zero, such as disabled ray tracing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BudgetSample {
    pub local_budget: Option<u64>,
    pub render_targets: Option<u64>,
    pub st_pool: Option<u64>,
    pub buffers: Option<u64>,
    /// Other texture-pool residency, including live bytes, holes and spare blocks.
    /// Excludes the tiles governed by this budget and bytes reported under other terms.
    pub texture_pool: Option<u64>,
    pub pc_only: Option<u64>,
    pub ray_tracing: Option<u64>,
}

/// A term required to calculate the texture budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Term {
    LocalBudget,
    RenderTargets,
    StPool,
    Buffers,
    TexturePool,
    PcOnly,
    RayTracing,
}

/// Why the current sample cannot supply a usable texture allocation limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetError {
    /// All measurements still needed, in budget order.
    Unmeasured(Vec<Term>),
    /// The budget cannot fit the requested minimum number of whole tiles.
    BelowMinimum {
        available_tiles: u64,
        minimum_tiles: u64,
    },
    /// The sample fits the minimum but growth still needs confirmation.
    Recovering {
        measured_tiles: u64,
        limit_tiles: u64,
        minimum_tiles: u64,
    },
}

impl BudgetSample {
    /// Subtract the measured reserves and profile margin, then round down to whole tiles.
    pub fn available_tiles(self, margin_bytes: u64) -> Result<u64, BudgetError> {
        let reserves = [
            (Term::RenderTargets, self.render_targets),
            (Term::StPool, self.st_pool),
            (Term::Buffers, self.buffers),
            (Term::TexturePool, self.texture_pool),
            (Term::PcOnly, self.pc_only),
            (Term::RayTracing, self.ray_tracing),
        ];
        let missing: Vec<_> = std::iter::once((Term::LocalBudget, self.local_budget))
            .chain(reserves)
            .filter_map(|(term, bytes)| bytes.is_none().then_some(term))
            .collect();
        if !missing.is_empty() {
            return Err(BudgetError::Unmeasured(missing));
        }

        let reserved: u128 = reserves
            .into_iter()
            .filter_map(|(_, bytes)| bytes.map(u128::from))
            .sum();
        let budget = u128::from(self.local_budget.expect("local budget was measured"));
        let available = budget.saturating_sub(reserved + u128::from(margin_bytes));
        Ok((available / u128::from(TILE_BYTES)) as u64)
    }
}

/// Caller-calibrated limits for one profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub margin_bytes: u64,
    pub minimum_tiles: u64,
    /// Ordinary growth needs at least this many spare tiles in each sample.
    /// A threshold above the noise's peak-to-peak range prevents oscillation,
    /// but headroom smaller than the threshold is left unused after a dip.
    pub growth_threshold_tiles: u64,
    /// Consecutive qualifying samples required for growth or minimum recovery.
    /// Values below two are treated as two.
    pub growth_samples: u32,
}

struct GrowthStreak {
    lowest_tiles: u64,
    samples: u32,
}

/// A tile limit that lowers immediately and grows only on sustained headroom.
pub struct TextureBudget {
    profile: Profile,
    limit: Option<u64>,
    growth_candidate: Option<GrowthStreak>,
}

impl TextureBudget {
    /// Start without a measured allocation limit.
    pub fn new(profile: Profile) -> Self {
        Self {
            profile,
            limit: None,
            growth_candidate: None,
        }
    }

    /// Report a conservative limit from this sample. An unmeasured term interrupts
    /// growth. On an unmeasured sample, callers must pause additional allocations
    /// rather than using a previous successful limit.
    /// The first complete sample establishes the limit immediately, without growth confirmation.
    pub fn update(&mut self, sample: BudgetSample) -> Result<u64, BudgetError> {
        let available = match sample.available_tiles(self.profile.margin_bytes) {
            Ok(tiles) => tiles,
            Err(error) => {
                self.growth_candidate = None;
                return Err(error);
            }
        };

        let minimum_tiles = self.profile.minimum_tiles;
        if available < minimum_tiles {
            self.limit = Some(available);
            self.growth_candidate = None;
            return Err(BudgetError::BelowMinimum {
                available_tiles: available,
                minimum_tiles,
            });
        }

        match self.limit {
            Some(limit)
                if available > limit
                    && (available - limit >= self.profile.growth_threshold_tiles
                        || limit < minimum_tiles) =>
            {
                let growing = self.growth_candidate.get_or_insert(GrowthStreak {
                    lowest_tiles: available,
                    samples: 0,
                });
                growing.lowest_tiles = growing.lowest_tiles.min(available);
                growing.samples += 1;
                if growing.samples >= self.profile.growth_samples.max(2) {
                    self.limit = Some(growing.lowest_tiles);
                    self.growth_candidate = None;
                }
            }
            Some(limit) if available > limit => self.growth_candidate = None,
            _ => {
                self.limit = Some(available);
                self.growth_candidate = None;
            }
        }

        let limit = self.limit.expect("a measured sample sets a limit");
        if limit < minimum_tiles {
            return Err(BudgetError::Recovering {
                measured_tiles: available,
                limit_tiles: limit,
                minimum_tiles,
            });
        }
        Ok(limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    fn sample(budget: u64) -> BudgetSample {
        BudgetSample {
            local_budget: Some(budget),
            render_targets: Some(768 * MIB),
            st_pool: Some(256 * MIB),
            buffers: Some(896 * MIB),
            texture_pool: Some(128 * MIB),
            pc_only: Some(384 * MIB),
            ray_tracing: Some(128 * MIB),
        }
    }

    #[test]
    fn synthetic_8_12_and_16_gib_cards_use_their_reported_budgets() {
        for (reported, expected_tiles) in [(7, 65_536), (11, 131_072), (15, 196_608)] {
            assert_eq!(
                sample(reported * GIB).available_tiles(512 * MIB),
                Ok(expected_tiles)
            );
        }
    }

    #[test]
    fn reports_every_missing_measurement_and_accepts_a_known_zero() {
        let mut measured = sample(7 * GIB);
        measured.buffers = None;
        measured.texture_pool = None;
        measured.ray_tracing = None;
        assert_eq!(
            measured.available_tiles(512 * MIB),
            Err(BudgetError::Unmeasured(vec![
                Term::Buffers,
                Term::TexturePool,
                Term::RayTracing
            ]))
        );
        assert_eq!(
            BudgetSample::default().available_tiles(0),
            Err(BudgetError::Unmeasured(vec![
                Term::LocalBudget,
                Term::RenderTargets,
                Term::StPool,
                Term::Buffers,
                Term::TexturePool,
                Term::PcOnly,
                Term::RayTracing,
            ]))
        );
        measured.buffers = Some(896 * MIB);
        measured.texture_pool = Some(128 * MIB);
        measured.ray_tracing = Some(0);
        assert_eq!(measured.available_tiles(512 * MIB), Ok(67_584));
    }

    #[test]
    fn rounds_down_and_saturates_when_reserves_exceed_the_reported_budget() {
        let mut measured = sample(3 * GIB + TILE_BYTES - 1);
        assert_eq!(measured.available_tiles(512 * MIB), Ok(0));
        measured.local_budget = Some(3 * GIB + TILE_BYTES);
        assert_eq!(measured.available_tiles(512 * MIB), Ok(1));
        measured.buffers = Some(u64::MAX);
        measured.pc_only = Some(u64::MAX);
        assert_eq!(measured.available_tiles(u64::MAX), Ok(0));
    }

    fn controller(growth_samples: u32) -> TextureBudget {
        TextureBudget::new(Profile {
            margin_bytes: 512 * MIB,
            minimum_tiles: 10,
            growth_threshold_tiles: 4,
            growth_samples,
        })
    }

    fn with_tiles(tiles: u64) -> BudgetSample {
        sample(3 * GIB + tiles * TILE_BYTES)
    }

    #[test]
    fn growth_uses_the_lowest_confirming_sample_and_drops_take_effect_immediately() {
        let mut budget = controller(2);
        for (available, expected) in [
            (20, 20),
            (22, 20),
            (19, 19),
            (24, 19),
            (21, 19),
            (26, 19),
            (24, 24),
            (23, 23),
            (25, 23),
        ] {
            assert_eq!(budget.update(with_tiles(available)), Ok(expected));
        }
    }

    #[test]
    fn recurring_two_sample_spikes_do_not_raise_a_three_sample_limit() {
        let mut budget = controller(3);
        for _ in 0..10 {
            for available in [20, 20, 26, 26] {
                assert_eq!(budget.update(with_tiles(available)), Ok(20));
            }
        }

        // Break the last noisy streak before the lasting rise starts.
        assert_eq!(budget.update(with_tiles(20)), Ok(20));
        for expected in [20, 20, 26, 26] {
            assert_eq!(budget.update(with_tiles(26)), Ok(expected));
        }
    }

    #[test]
    fn headroom_equal_to_the_threshold_can_confirm_growth() {
        let mut budget = controller(3);
        assert_eq!(budget.update(with_tiles(20)), Ok(20));
        for expected in [20, 20, 24] {
            assert_eq!(budget.update(with_tiles(24)), Ok(expected));
        }
    }

    #[test]
    fn growth_settings_below_two_still_require_two_confirmations() {
        for growth_samples in [0, 1] {
            let mut budget = controller(growth_samples);
            assert_eq!(budget.update(with_tiles(20)), Ok(20));
            assert_eq!(budget.update(with_tiles(26)), Ok(20));
            assert_eq!(budget.update(with_tiles(26)), Ok(26));
        }
    }

    #[test]
    fn missing_measurement_breaks_an_increase_streak() {
        let mut budget = controller(2);
        assert_eq!(budget.update(with_tiles(20)), Ok(20));
        assert_eq!(budget.update(with_tiles(26)), Ok(20));
        assert!(budget.update(BudgetSample::default()).is_err());
        assert_eq!(budget.update(with_tiles(25)), Ok(20));
        assert_eq!(budget.update(with_tiles(27)), Ok(25));
    }

    #[test]
    fn a_limit_below_the_minimum_is_reported_with_its_actual_tile_count() {
        let mut budget = controller(2);
        assert_eq!(budget.update(with_tiles(10)), Ok(10));
        assert_eq!(
            budget.update(with_tiles(9)),
            Err(BudgetError::BelowMinimum {
                available_tiles: 9,
                minimum_tiles: 10,
            })
        );
        assert_eq!(
            budget.update(sample(0)),
            Err(BudgetError::BelowMinimum {
                available_tiles: 0,
                minimum_tiles: 10,
            })
        );
    }

    #[test]
    fn minimum_recovery_uses_the_configured_streak_without_the_growth_threshold() {
        let mut budget = controller(3);
        let below = Err(BudgetError::BelowMinimum {
            available_tiles: 9,
            minimum_tiles: 10,
        });
        let recovering = Err(BudgetError::Recovering {
            measured_tiles: 10,
            limit_tiles: 9,
            minimum_tiles: 10,
        });
        assert_eq!(budget.update(with_tiles(9)), below);
        assert_eq!(budget.update(with_tiles(10)), recovering);
        assert_eq!(budget.update(with_tiles(10)), recovering);
        assert_eq!(budget.update(with_tiles(9)), below);
        assert_eq!(budget.update(with_tiles(10)), recovering);
        assert_eq!(budget.update(with_tiles(10)), recovering);
        assert_eq!(budget.update(with_tiles(10)), Ok(10));
    }
}
