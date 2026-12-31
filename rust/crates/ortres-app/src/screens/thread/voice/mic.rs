//! The microphone. It is open only while a [`Recording`] lives.

use std::any::Any;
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

/// Opens a source of samples that writes into the sink.
pub type Open = fn(&Sink) -> Result<Recording, OpenError>;

fn failure(error: &cpal::Error) -> OpenError {
    if error.kind() == ErrorKind::PermissionDenied {
        OpenError::Blocked
    } else {
        OpenError::Failed
    }
}

/// Opens the system's default microphone.
pub fn open(sink: &Sink) -> Result<Recording, OpenError> {
    let device = cpal::default_host()
        .default_input_device()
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
