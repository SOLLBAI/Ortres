//! The microphone. It is open only while a [`Recording`] lives.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig};

use super::pcm::{Capture, Fault};

/// Why the microphone could not be opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// The system refused access to it.
    Blocked,
    /// There is none, or it could not be started.
    Failed,
}

/// The open microphone. Dropping it releases the device.
pub struct Recording {
    _held: Box<dyn Any>,
}

impl Recording {
    pub fn new(held: impl Any) -> Self {
        Self {
            _held: Box::new(held),
        }
    }
}

pub type Sink = Arc<Mutex<Capture>>;

/// Opens a source of samples that writes into the sink: the device with this id, or the system's
/// default for an empty one.
pub type Open = fn(&Sink, &str) -> Result<Recording, OpenError>;

/// The microphones that are connected now, as `(id, name)`.
pub fn list() -> Vec<(String, String)> {
    let Ok(devices) = cpal::default_host().input_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|device| {
            let id = device.id().ok()?.to_string();
            let name = device.description().ok()?.name().to_owned();
            Some((id, name))
        })
        .collect()
}

fn failure(error: &cpal::Error) -> OpenError {
    if error.kind() == ErrorKind::PermissionDenied {
        OpenError::Blocked
    } else {
        OpenError::Failed
    }
}

/// Opens a microphone.
pub fn open(sink: &Sink, id: &str) -> Result<Recording, OpenError> {
    let host = cpal::default_host();
    let chosen = id
        .parse::<cpal::DeviceId>()
        .ok()
        .and_then(|id| host.device_by_id(&id));
    let device = chosen
        .or_else(|| host.default_input_device())
        .ok_or(OpenError::Failed)?;
    let supported = device
        .default_input_config()
        .map_err(|error| failure(&error))?;
    let format = supported.sample_format();
    let config = supported.config();
    if !sink
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .listen(config.sample_rate, config.channels)
    {
        return Err(OpenError::Failed);
    }
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, sink),
        SampleFormat::I16 => build::<i16>(&device, config, sink),
        SampleFormat::I32 => build::<i32>(&device, config, sink),
        SampleFormat::U16 => build::<u16>(&device, config, sink),
        SampleFormat::U8 => build::<u8>(&device, config, sink),
        SampleFormat::I8 => build::<i8>(&device, config, sink),
        _ => return Err(OpenError::Failed),
    }
    .map_err(|error| failure(&error))?;
    stream.play().map_err(|error| failure(&error))?;
    Ok(Recording::new(stream))
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    sink: &Sink,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let (data, errors) = (Arc::clone(sink), Arc::clone(sink));
    let mut block = Vec::new();
    device.build_input_stream(
        config,
        move |input: &[T], _| {
            block.clear();
            block.extend(input.iter().map(|sample| f32::from_sample_(*sample)));
            data.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .feed(&block);
        },
        move |error: cpal::Error| {
            let fault = match error.kind() {
                // The stream goes on after these.
                ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied => return,
                ErrorKind::DeviceNotAvailable => Fault::Disconnected,
                _ => Fault::Failed,
            };
            errors.lock().unwrap_or_else(PoisonError::into_inner).fault = Some(fault);
        },
        None,
    )
}

/// Sound on its way to the speakers. Dropping it stops it.
pub struct Playback {
    _held: Option<cpal::Stream>,
    /// How many of the recording's samples have been played.
    pub at: Arc<AtomicUsize>,
    pub failed: Arc<AtomicBool>,
}

/// Plays 16 kHz mono samples on the system's default speakers, from the sample `from` on.
pub fn play(samples: Arc<Vec<f32>>, from: usize) -> Option<Playback> {
    let device = cpal::default_host().default_output_device()?;
    let supported = device.default_output_config().ok()?;
    let format = supported.sample_format();
    let config = supported.config();
    let at = Arc::new(AtomicUsize::new(from));
    let failed = Arc::new(AtomicBool::new(false));
    let build = match format {
        SampleFormat::F32 => output::<f32>,
        SampleFormat::I16 => output::<i16>,
        SampleFormat::I32 => output::<i32>,
        SampleFormat::U16 => output::<u16>,
        _ => return None,
    };
    let stream = build(&device, config, samples, Arc::clone(&at), &failed).ok()?;
    stream.play().ok()?;
    Some(Playback {
        _held: Some(stream),
        at,
        failed,
    })
}

fn output<T>(
    device: &cpal::Device,
    config: StreamConfig,
    samples: Arc<Vec<f32>>,
    at: Arc<AtomicUsize>,
    failed: &Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels).max(1);
    let step = f64::from(super::pcm::RATE) / f64::from(config.sample_rate);
    let mut position = at.load(Ordering::Relaxed) as f64;
    let failed = Arc::clone(failed);
    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            for frame in out.chunks_mut(channels) {
                let value = samples.get(position as usize).copied().unwrap_or(0.0);
                frame.fill(T::from_sample_(value));
                position += step;
            }
            at.store((position as usize).min(samples.len()), Ordering::Relaxed);
        },
        move |_| failed.store(true, Ordering::Relaxed),
        None,
    )
}
