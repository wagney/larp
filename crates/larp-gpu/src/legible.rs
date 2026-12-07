//! The performance panel (F9) and the pipelines' progress sized by the
//! panels' own option (`panel_scale`, F10, `LARP_PANEL_SCALE`), at a whole
//! scale so their text stays sharp. At 100 % (the default) nothing changes.
//!
//! larp draws those panels at 0.75 of their font's size times the screen's
//! DPI over 96, times the stretch between the back buffer and the window
//! (about 2.16 for a 4K output in a window about 1000 pixels high on a
//! 1080p screen), in eighths. That is a fractional number of back-buffer
//! pixels per font pixel, so every glyph is resampled, and the window's
//! shrink to the screen blurs it again: the numbers are small and soft.
//! larp's `panel_scale` sizes only the small panel, which is painted with
//! Windows' fonts at its final size and is sharp already.
//!
//! With `panel_scale` away from 100 %, the same product times `panel_scale`
//! is rounded to a whole number of back-buffer pixels (at least 1)
//! ([`whole`]), so the glyphs are drawn without resampling and the one
//! option sizes every panel. If the panel does not fit the output at that
//! scale, the scale steps down, one whole value at a time, to the largest
//! that fits in width and height ([`fit`]); a panel that does not fit at 1
//! is dropped as larp drops it. At 100 % larp's own scale is kept, so the
//! default look is upstream's. The settings menu (F10) already uses a whole
//! scale and is not touched.

/// Whether the panels' option is away from 100 % (`panel`, 1 at 100 %).
fn snapping(panel: f32) -> bool {
    (panel - 1.0).abs() > 0.001
}

/// The corner panels' scale: larp's own (`base`, the screen's text scale
/// times the stretch, before its rounding) times the panels' option
/// (`panel`, 1 at 100 %), rounded to a whole number, at least 1. `None` at
/// 100 %: larp's own scale is kept.
pub(crate) fn whole(base: f32, panel: f32) -> Option<f32> {
    snapping(panel).then(|| (base * panel).round().max(1.0))
}

/// The largest whole scale, from `scale` down to 1, at which a panel of
/// `units` (width, height, before scaling) fits an output of `out` pixels;
/// 1 if none does (larp's own check then drops the panel). A fractional
/// scale is floored, never raised. `None` at 100 %: larp's own scale and
/// its own check are kept.
pub(crate) fn fit(scale: f32, units: (u32, u32), out: (u32, u32)) -> Option<f32> {
    snapping(crate::overlay::panels::scale()).then(|| step_down(scale, units, out))
}

fn step_down(scale: f32, units: (u32, u32), out: (u32, u32)) -> f32 {
    let px = |v: u32, s: f32| (v as f32 * s).round() as u32;
    let mut s = scale.floor().max(1.0);
    while s > 1.0 && (px(units.0, s) > out.0 || px(units.1, s) > out.1) {
        s -= 1.0;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::{step_down, whole};

    /// larp's own base: 0.75 × dpi / 96 × stretch.
    fn base(back_height: u32, client_height: u32, dpi: u32) -> f32 {
        0.75 * dpi as f32 / 96.0 * back_height as f32 / client_height as f32
    }

    #[test]
    fn at_100_percent_larps_own_scale_is_kept() {
        assert_eq!(whole(base(2160, 1000, 96), 1.0), None);
        assert_eq!(whole(base(1080, 1080, 96), 1.0), None);
    }

    #[test]
    fn the_scale_is_whole_and_follows_the_stretch() {
        // At 110 %: 4K output on a 1080p screen at 96 DPI, borderless (1.65)
        // and in a window (1.79), becomes 2.
        assert_eq!(whole(base(2160, 1080, 96), 1.1), Some(2.0));
        assert_eq!(whole(base(2160, 1000, 96), 1.1), Some(2.0));
        // Output the size of the screen: 0.825 becomes 1.
        assert_eq!(whole(base(1080, 1080, 96), 1.1), Some(1.0));
        // A window larger than the back buffer never goes under one pixel.
        assert_eq!(whole(base(1080, 2160, 96), 1.1), Some(1.0));
        // 150 % text scale (144 DPI) at 4K: 2.475 becomes 2.
        assert_eq!(whole(base(2160, 1080, 144), 1.1), Some(2.0));
    }

    #[test]
    fn the_panels_option_moves_it_in_whole_steps() {
        // 4K in a window at 96 DPI (1.62 before rounding).
        let b = base(2160, 1000, 96);
        assert_eq!(whole(b, 0.5), Some(1.0));
        assert_eq!(whole(b, 1.5), Some(2.0));
        assert_eq!(whole(b, 2.0), Some(3.0));
        // 1080p at 96 DPI: 150 % is 1.125, still 1; 200 % is 2.
        assert_eq!(whole(base(1080, 1080, 96), 1.5), Some(1.0));
        assert_eq!(whole(base(1080, 1080, 96), 2.0), Some(2.0));
    }

    #[test]
    fn a_scale_that_does_not_fit_steps_down() {
        // The F9 panel with its usual rows: 305 units high with its insets.
        // At 8 it is 2440 pixels against 2160: 7 fits.
        assert_eq!(step_down(8.0, (200, 305), (3840, 2160)), 7.0);
        // Too wide is stepped down as well as too high.
        assert_eq!(step_down(4.0, (1000, 100), (3840, 2160)), 3.0);
        // A scale that fits is kept.
        assert_eq!(step_down(2.0, (200, 305), (3840, 2160)), 2.0);
        // Nothing under 1: larp's own check drops a panel that does not fit.
        assert_eq!(step_down(3.0, (5000, 100), (3840, 2160)), 1.0);
        // A fractional scale is floored, never raised.
        assert_eq!(step_down(2.5, (200, 305), (3840, 2160)), 2.0);
    }
}
