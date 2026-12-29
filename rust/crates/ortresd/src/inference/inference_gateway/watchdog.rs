//! Port of `apps/server/src/inference/InferenceWatchdog.ts`: whether a reply ran away.

use super::usage_meter::DeltaChannel;
use crate::inference_stops::InferenceStopReason;

/// A loop is an exact repeat: a unit of 64-1024 characters (a shorter one is counted as its
/// smallest multiple of 64) back to back at least 8 times and over at least 4 KiB, seen at two
/// checks in a row. Checks run each time a channel grows by 1 KiB, over its last 16 KiB.
const WINDOW_UNITS: usize = 16 * 1024;
const CHECK_EVERY_UNITS: usize = 1024;
const MIN_UNIT: usize = 64;
const MAX_UNIT: usize = 1024;
const MIN_REPEATS: usize = 8;
const MIN_SPAN: usize = 4 * 1024;
const PROBE_UNITS: usize = 64;
/// Without an answer or a tool call, this much reasoning is a model thinking in circles.
const REASONING_LIMIT_UNITS: usize = 128 * 1024;

/// Whether `text`, in UTF-16, ends in one unit repeated back to back over the loop thresholds.
fn ends_in_loop(text: &[u16]) -> bool {
    if text.len() < MIN_SPAN {
        return false;
    }
    let (before, probe) = text.split_at(text.len() - PROBE_UNITS);
    // The nearest earlier copy of the tail gives the repeat's period.
    let earlier = text.get(..text.len() - 1).unwrap_or_default();
    let previous = earlier
        .windows(PROBE_UNITS)
        .rposition(|window| window == probe);
    let Some(previous) = previous else {
        return false;
    };
    let period = before.len() - previous;
    let unit = if period < MIN_UNIT {
        period * MIN_UNIT.div_ceil(period)
    } else {
        period
    };
    let span = (unit * MIN_REPEATS).max(MIN_SPAN);
    if unit > MAX_UNIT || span > text.len() {
        return false;
    }
    let tail = text.get(text.len() - span..).unwrap_or_default();
    tail.get(unit..) == tail.get(..span - unit)
}

#[derive(Default)]
struct Channel {
    window: Vec<u16>,
    grown: usize,
    suspected: bool,
}

impl Channel {
    /// Whether the text is found to repeat at two checks in a row.
    fn loops(&mut self, text: &str) -> bool {
        let before = self.window.len();
        self.window.extend(text.encode_utf16());
        self.grown += self.window.len() - before;
        if self.window.len() > WINDOW_UNITS {
            self.window.drain(..self.window.len() - WINDOW_UNITS);
        }
        if self.grown < CHECK_EVERY_UNITS {
            return false;
        }
        self.grown = 0;
        let looping = ends_in_loop(&self.window);
        std::mem::replace(&mut self.suspected, looping) && looping
    }
}

/// Tool arguments are never checked for loops: a written file may well repeat itself.
#[derive(Default)]
pub struct InferenceWatchdog {
    answer: Channel,
    reasoning: Channel,
    reasoning_units: usize,
    answered: bool,
}

impl InferenceWatchdog {
    /// Feeds one piece of generated text. Why to stop, once there is a reason.
    pub fn on_delta(&mut self, channel: DeltaChannel, text: &str) -> Option<InferenceStopReason> {
        let loops = match channel {
            DeltaChannel::Tool => {
                self.answered = true;
                return None;
            }
            DeltaChannel::Answer => {
                self.answered = true;
                self.answer.loops(text)
            }
            DeltaChannel::Reasoning => {
                self.reasoning_units += text.encode_utf16().count();
                self.reasoning.loops(text)
            }
        };
        if loops {
            return Some(InferenceStopReason::Loop);
        }
        (!self.answered && self.reasoning_units > REASONING_LIMIT_UNITS)
            .then_some(InferenceStopReason::ReasoningLimit)
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn finds_only_long_exact_repeats() {
        for (text, loops) in [
            ("[],".repeat(2_000), true),
            ("x".repeat(4_096), true),
            ("x".repeat(4_095), false),
            (format!("{}\n", "0123456789".repeat(10)).repeat(60), true),
            ((0..2_000).map(|at| format!("{at} ")).collect(), false),
            // A unit past the limit, however often it repeats.
            (format!("{}|", "a b".repeat(400)).repeat(12), false),
        ] {
            assert_eq!(ends_in_loop(&units(&text)), loops, "{} units", text.len());
        }
    }

    #[test]
    fn leaves_the_arguments_of_tools_alone() {
        let mut watchdog = InferenceWatchdog::default();
        let reasons =
            (0..40).filter_map(|_| watchdog.on_delta(DeltaChannel::Tool, &"[],".repeat(200)));
        assert_eq!(reasons.count(), 0);
        // Reasoning after a call may be as long as it likes.
        let long: String = (0..60_000).map(|at| format!("{at} ")).collect();
        assert_eq!(watchdog.on_delta(DeltaChannel::Reasoning, &long), None);
    }
}
