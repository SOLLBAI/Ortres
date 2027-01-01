//! The band of light that runs over what the agent does now: `live-activity-focus` in the web
//! app's `index.css`.

use std::ops::Range;
use std::time::Duration;

use gpui_kit::*;

/// One run of the band over the text.
const ROUND_MS: i64 = 2_200;
/// The web app moves it in steps, too: a smooth one would draw the window at the full rate.
const STEPS: i64 = 30;
pub const STEP: Duration = Duration::from_millis((ROUND_MS / STEPS) as u64);
/// Half of the 4.5 rem of the band, in letters of this text size.
const REACH: f32 = 5.;

/// How strong the light is on each letter of a text with `count` letters, from 0 to 1.
fn strengths(count: usize, now: i64) -> impl Iterator<Item = f32> {
    let step = now.rem_euclid(ROUND_MS) * STEPS / ROUND_MS;
    // It starts before the first letter and ends after the last one.
    let middle = step as f32 / STEPS as f32 * (count as f32 + 2. * REACH) - REACH;
    (0..count).map(move |at| (1. - (at as f32 + 0.5 - middle).abs() / REACH).max(0.))
}

/// The letters that the light is on, each in its colour between `dim` and `bright`.
pub fn colors(
    text: &str,
    now: i64,
    dim: Hsla,
    bright: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let count = text.chars().count();
    text.char_indices()
        .zip(strengths(count, now))
        .filter(|(_, strength)| *strength > 0.)
        .map(|((at, letter), strength)| {
            let color = dim.blend(bright.opacity(strength));
            (at..at + letter.len_utf8(), HighlightStyle::from(color))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn lit(now: i64) -> Vec<usize> {
        let (dim, bright) = (gpui_kit::black(), gpui_kit::white());
        let colors = colors("Đang nghĩ về nó", now, dim, bright);
        colors.iter().map(|(range, _)| range.start).collect()
    }

    #[test]
    fn the_light_goes_from_the_first_letter_to_the_last() {
        assert!(lit(0).is_empty());
        let (early, late) = (lit(ROUND_MS / 4), lit(ROUND_MS * 3 / 4));
        assert!(early.first() < late.first() && early.last() < late.last());
        assert_eq!(lit(ROUND_MS), lit(0));
        let whole = "Đang nghĩ về nó";
        assert!(late.iter().all(|at| whole.is_char_boundary(*at)));
    }
}
