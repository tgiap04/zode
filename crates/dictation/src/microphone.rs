//! The microphone, open from [`Microphone::open`] until the capture is dropped.

use std::any::Any;

use anyhow::{Context as _, Result};
use audio::AudioSettings;
use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{FromSample, SizedSample};
use futures::channel::mpsc;
use gpui::{App, Task};
use settings::Settings as _;

use crate::engine::Access;

pub type Chunk = Result<Vec<f32>, String>;

pub struct Capture {
    pub sample_rate: u32,
    /// Sound with one channel, or why it stopped.
    pub audio: mpsc::UnboundedReceiver<Chunk>,
    /// Dropping it closes the microphone.
    pub guard: Box<dyn Any>,
}

pub trait Microphone {
    /// Asks the system for the microphone, showing its question if it has not
    /// been answered.
    fn request_access(&self, cx: &mut App) -> Task<Access>;

    /// Opens the microphone of this name, or the one of the audio settings.
    fn open(&self, name: Option<&str>, cx: &mut App) -> Result<Capture>;
}

pub(crate) struct SystemMicrophone;

impl Microphone for SystemMicrophone {
    fn request_access(&self, cx: &mut App) -> Task<Access> {
        #[cfg(target_os = "macos")]
        {
            crate::apple::request_microphone_access(cx)
        }
        #[cfg(not(target_os = "macos"))]
        {
            // Elsewhere a refusal shows when the device is opened.
            let _ = cx;
            Task::ready(Access::Granted)
        }
    }

    fn open(&self, name: Option<&str>, cx: &mut App) -> Result<Capture> {
        let device = match name {
            Some(name) => cpal::default_host()
                .input_devices()
                .context("Could not list the microphones")?
                .find(|device| {
                    device
                        .description()
                        .is_ok_and(|description| description.name() == name)
                })
                .with_context(|| format!("No microphone named “{name}” was found"))?,
            None => {
                let chosen = AudioSettings::get_global(cx).input_audio_device.clone();
                audio::resolve_device(chosen.as_ref(), true)?
            }
        };
        let supported = device
            .default_input_config()
            .context("Could not read the microphone's format")?;
        let config = supported.config();
        let (sender, audio) = mpsc::unbounded();
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => input_stream::<f32>(&device, &config, sender),
            cpal::SampleFormat::F64 => input_stream::<f64>(&device, &config, sender),
            cpal::SampleFormat::I16 => input_stream::<i16>(&device, &config, sender),
            cpal::SampleFormat::I32 => input_stream::<i32>(&device, &config, sender),
            cpal::SampleFormat::U16 => input_stream::<u16>(&device, &config, sender),
            cpal::SampleFormat::U8 => input_stream::<u8>(&device, &config, sender),
            format => anyhow::bail!("The microphone's sample format {format} is not supported"),
        }?;
        stream.play().context("Could not start the microphone")?;
        Ok(Capture {
            sample_rate: config.sample_rate,
            audio,
            guard: Box::new(OpenStream(stream)),
        })
    }
}

struct OpenStream(cpal::Stream);

impl Drop for OpenStream {
    fn drop(&mut self) {
        // Stopped first, so the microphone is let go even if something else
        // still holds the stream.
        if let Err(error) = self.0.pause() {
            log::warn!("could not stop the microphone: {error}");
        }
    }
}

fn input_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    sender: mpsc::UnboundedSender<Chunk>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels.max(1));
    let errors = sender.clone();
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                // A closed channel means listening is over and the stream is
                // about to be dropped.
                if sender.unbounded_send(Ok(mono(data, channels))).is_err() {
                    log::trace!("sound arrived after listening ended");
                }
            },
            move |error| {
                if errors.unbounded_send(Err(error.to_string())).is_err() {
                    log::debug!("the microphone failed after listening ended: {error}");
                }
            },
            None,
        )
        .context("Could not open the microphone")
}

fn mono<T>(data: &[T], channels: usize) -> Vec<f32>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    data.chunks_exact(channels)
        .map(|frame| {
            let sum: f32 = frame
                .iter()
                .map(|sample| <f32 as FromSample<T>>::from_sample_(*sample))
                .sum();
            sum / channels as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_mixed_into_one() {
        assert_eq!(mono(&[1.0f32, 0.0, 0.5, 0.5, 1.0], 2), vec![0.5, 0.5]);
        assert_eq!(mono(&[i16::MIN, 0], 1), vec![-1.0, 0.0]);
    }
}
