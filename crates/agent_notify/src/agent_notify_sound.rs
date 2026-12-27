//! The sound file a notification plays in place of the operating system's own.

use std::{io::Cursor, path::Path, sync::Arc};

use anyhow::{Context as _, Result};

/// A sound file is read into memory whole.
const MAX_SOUND_BYTES: u64 = 10 * 1024 * 1024;

/// Plays an already checked sound file at a volume. Held by the notifier so
/// that tests record instead of making a noise.
pub(crate) type PlaySound = Arc<dyn Fn(Vec<u8>, f32) + Send + Sync>;

/// Reads `path` and makes sure it is a sound this editor can play. Blocks, so
/// it belongs on the background executor.
pub(crate) fn load_sound(path: &Path) -> Result<Vec<u8>> {
    let metadata = std::fs::metadata(path).context("cannot read it")?;
    // A pipe or a device would never finish being read.
    anyhow::ensure!(metadata.is_file(), "it is not a file");
    anyhow::ensure!(
        metadata.len() <= MAX_SOUND_BYTES,
        "it is larger than {MAX_SOUND_BYTES} bytes"
    );
    let data = std::fs::read(path).context("cannot read it")?;
    rodio::Decoder::new(Cursor::new(data.clone())).context("it is not a sound")?;
    Ok(data)
}

#[cfg(not(test))]
pub(crate) fn default_player() -> PlaySound {
    Arc::new(device::play)
}

/// Silent: no test may make a sound.
#[cfg(test)]
pub(crate) fn default_player() -> PlaySound {
    Arc::new(|_, _| {})
}

#[cfg(not(test))]
mod device {
    use std::{
        io::Cursor,
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    use anyhow::{Context as _, Result};
    use rodio::{Decoder, DeviceSinkBuilder, Player, Source as _};
    use util::ResultExt as _;

    /// A notification is a chime; a whole song picked by mistake stops here.
    const MAX_PLAYING_TIME: Duration = Duration::from_secs(10);

    /// One at a time: several agents finishing together make one sound.
    static PLAYING: AtomicBool = AtomicBool::new(false);

    pub(super) fn play(data: Vec<u8>, volume: f32) {
        if PLAYING.swap(true, Ordering::SeqCst) {
            return;
        }
        // Its own thread: the output stream has to stay where it was opened,
        // and waiting for the end blocks.
        let spawned = std::thread::Builder::new()
            .name("notification-sound".into())
            .spawn(move || {
                play_to_the_end(data, volume).log_err();
                PLAYING.store(false, Ordering::SeqCst);
            });
        if spawned.log_err().is_none() {
            PLAYING.store(false, Ordering::SeqCst);
        }
    }

    fn play_to_the_end(data: Vec<u8>, volume: f32) -> Result<()> {
        let source = Decoder::new(Cursor::new(data)).context("decoding the notification sound")?;
        let mut sink = DeviceSinkBuilder::open_default_sink()
            .context("opening an audio output for the notification sound")?;
        sink.log_on_drop(false);
        let player = Player::connect_new(sink.mixer());
        player.set_volume(volume);
        player.append(source.take_duration(MAX_PLAYING_TIME));
        player.sleep_until_end();
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_sound_file_loads_and_anything_else_is_refused() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let sound = directory.path().join("chime.wav");
        std::fs::write(&sound, silent_wav())?;
        assert_eq!(load_sound(&sound)?, silent_wav());

        let text = directory.path().join("notes.wav");
        std::fs::write(&text, "not a sound")?;
        assert!(load_sound(&text).is_err());

        let empty = directory.path().join("empty.wav");
        std::fs::write(&empty, "")?;
        assert!(load_sound(&empty).is_err());

        assert!(load_sound(&directory.path().join("missing.wav")).is_err());
        assert!(load_sound(directory.path()).is_err());

        let huge = directory.path().join("huge.wav");
        std::fs::File::create(&huge)?.set_len(MAX_SOUND_BYTES + 1)?;
        assert!(load_sound(&huge).is_err());
        Ok(())
    }

    /// A few samples of silence in a WAV file.
    pub(crate) fn silent_wav() -> Vec<u8> {
        let samples = [0u8; 64];
        let data_length = samples.len() as u32;
        let mut wav = Vec::with_capacity(44 + samples.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_length).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        // PCM, one channel, 8000 Hz, 16 bits.
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_length.to_le_bytes());
        wav.extend_from_slice(&samples);
        wav
    }
}
