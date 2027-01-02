//! Short chimes for thread alerts, synthesised and played on the default output device.
//! A stream exists only while a chime plays, so nothing holds the audio device when silent.

use std::sync::Arc;
#[cfg(test)]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

/// The alert a chime belongs to: completion and input use different pitches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chime {
    Completion,
    Input,
}

pub const SAMPLE_RATE: u32 = 48_000;
pub const LENGTH_MS: u32 = 550;
/// Completion's recording was 1.9 LU louder than input's; trim it to match.
const COMPLETION_TRIM: f32 = 0.803_5;
const INPUT_GAIN: f32 = 0.22;

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static PLAYED: OnceLock<std::sync::Mutex<Vec<Chime>>> = OnceLock::new();

/// How many chimes are playing right now; zero when no audio device is held.
pub fn active() -> usize {
    ACTIVE.load(Ordering::SeqCst)
}

#[cfg(test)]
pub fn take_played() -> Vec<Chime> {
    std::mem::take(&mut *PLAYED.get_or_init(Default::default).lock().unwrap())
}

#[cfg(test)]
pub fn played() -> Vec<Chime> {
    PLAYED.get_or_init(Default::default).lock().unwrap().clone()
}

/// The gain of a chime relative to a full-scale sine.
pub fn gain(chime: Chime) -> f32 {
    match chime {
        Chime::Completion => INPUT_GAIN * COMPLETION_TRIM,
        Chime::Input => INPUT_GAIN,
    }
}

/// The mono samples of a chime at [`SAMPLE_RATE`].
pub fn samples(chime: Chime) -> Vec<f32> {
    let notes: &[(f32, u32)] = match chime {
        Chime::Completion => &[(880.0, 180), (1174.66, 230)],
        Chime::Input => &[(659.25, 180), (523.25, 230)],
    };
    let gap_ms = 40;
    let mut out = Vec::with_capacity((SAMPLE_RATE * LENGTH_MS / 1_000) as usize);
    let amplitude = gain(chime);
    for (index, &(frequency, duration_ms)) in notes.iter().enumerate() {
        if index > 0 {
            let gap = (SAMPLE_RATE * gap_ms / 1_000) as usize;
            out.extend(std::iter::repeat_n(0.0, gap));
        }
        let count = (SAMPLE_RATE * duration_ms / 1_000) as usize;
        let attack = ((SAMPLE_RATE * 8 / 1_000) as usize).min(count / 4).max(1);
        let release = ((SAMPLE_RATE * 20 / 1_000) as usize).min(count / 2).max(1);
        for sample in 0..count {
            let time = sample as f32 / SAMPLE_RATE as f32;
            let envelope = if sample < attack {
                sample as f32 / attack as f32
            } else if sample >= count - release {
                (count - sample) as f32 / release as f32
            } else {
                1.0
            };
            out.push((std::f32::consts::TAU * frequency * time).sin() * envelope * amplitude);
        }
    }
    out.resize((SAMPLE_RATE * LENGTH_MS / 1_000) as usize, 0.0);
    out
}

struct ActiveGuard;

impl ActiveGuard {
    fn start() -> Self {
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Plays `chime` once in the background. Failing to open a device is silent.
pub fn play(chime: Chime) {
    #[cfg(test)]
    PLAYED
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .push(chime);
    let samples = Arc::new(samples(chime));
    let active = ActiveGuard::start();
    let _ = std::thread::Builder::new()
        .name("ortres-chime".to_owned())
        .spawn(move || {
            let _active = active;
            play_blocking(samples);
        });
}

fn play_blocking(samples: Arc<Vec<f32>>) {
    let Some(device) = cpal::default_host().default_output_device() else {
        return;
    };
    let Ok(supported) = device.default_output_config() else {
        return;
    };
    let format = supported.sample_format();
    let config = supported.config();
    let position = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let build = match format {
        SampleFormat::F32 => output::<f32>,
        SampleFormat::I16 => output::<i16>,
        SampleFormat::I32 => output::<i32>,
        SampleFormat::U16 => output::<u16>,
        _ => return,
    };
    let Ok(stream) = build(
        &device,
        config,
        Arc::clone(&samples),
        Arc::clone(&position),
        Arc::clone(&finished),
    ) else {
        return;
    };
    if stream.play().is_err() {
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(u64::from(LENGTH_MS) + 500);
    while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    // Dropping the stream releases the device.
    drop(stream);
}

fn output<T>(
    device: &cpal::Device,
    config: StreamConfig,
    samples: Arc<Vec<f32>>,
    position: Arc<AtomicUsize>,
    finished: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels).max(1);
    let step = f64::from(SAMPLE_RATE) / f64::from(config.sample_rate);
    let mut at = position.load(Ordering::Relaxed) as f64;
    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            for frame in out.chunks_mut(channels) {
                let value = samples.get(at as usize).copied().unwrap_or(0.0);
                frame.fill(T::from_sample_(value));
                at += step;
            }
            position.store((at as usize).min(samples.len()), Ordering::Relaxed);
            if at >= samples.len() as f64 {
                finished.store(true, Ordering::Release);
            }
        },
        |_| {},
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_and_input_have_distinct_pitches_and_matched_loudness() {
        let completion = samples(Chime::Completion);
        let input = samples(Chime::Input);
        assert_eq!(completion.len(), (SAMPLE_RATE * LENGTH_MS / 1_000) as usize);
        assert_eq!(input.len(), completion.len());
        let rms = |samples: &[f32]| {
            (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32)
                .sqrt()
        };
        let difference = 20.0 * (rms(&completion) / rms(&input)).log10();
        assert!((difference + 1.9).abs() < 0.15, "{difference} dB");
        assert_ne!(completion.iter().map(|s| s.abs()).fold(0.0, f32::max), 0.0);
        assert!((gain(Chime::Completion) / gain(Chime::Input) - COMPLETION_TRIM).abs() < 1e-6);
    }

    #[test]
    fn playing_finishes_without_holding_the_device() {
        play_blocking(Arc::new(samples(Chime::Input)));
        assert_eq!(active(), 0);
    }
}
