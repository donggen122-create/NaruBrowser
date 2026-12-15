// The profile's chosen completion sound. The original file is selected in the extension;
// the profile keeps just its display name and a bounded copy of the audio.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::Path,
};

const FILE: &str = "completion-sound.json";
const MAX_WAV: usize = 1024 * 1024;
const MAX_ENCODED: usize = MAX_WAV.div_ceil(3) * 4;
const INVALID: &str = "10초 이내, 1 MiB 이하의 PCM WAV 파일을 선택하세요.";
const SAVE_FAILED: &str = "완료 알림 소리를 저장하지 못했습니다.";

#[derive(Serialize, Deserialize)]
struct Stored {
    name: String,
    wav_base64: String,
}

pub(super) struct Sound {
    name: String,
    bytes: Vec<u8>,
}

impl Sound {
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    fn decode(name: String, encoded: &str) -> Result<Self, String> {
        if name.is_empty()
            || name.chars().count() > 255
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
            || encoded.len() > MAX_ENCODED
        {
            return Err(INVALID.into());
        }
        let bytes = STANDARD.decode(encoded).map_err(|_| INVALID)?;
        if !valid_wav(&bytes) {
            return Err(INVALID.into());
        }
        Ok(Self { name, bytes })
    }

    pub(super) fn load(dir: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        File::open(dir.join(FILE))
            .ok()?
            .take((MAX_ENCODED + 4096) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        let Stored { name, wav_base64 } = serde_json::from_slice(&bytes).ok()?;
        Self::decode(name, &wav_base64).ok()
    }

    pub(super) fn save(dir: &Path, name: String, wav_base64: String) -> Result<Self, String> {
        let sound = Self::decode(name.clone(), &wav_base64)?;
        let bytes = serde_json::to_vec(&Stored { name, wav_base64 }).map_err(|_| SAVE_FAILED)?;
        let temporary = dir.join(format!("completion-sound-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            crate::ai_workspace::replace_file(&temporary, &dir.join(FILE))
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
            return Err(SAVE_FAILED.into());
        }
        Ok(sound)
    }

    pub(super) fn reset(dir: &Path) -> Result<(), String> {
        match fs::remove_file(dir.join(FILE)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => Err(SAVE_FAILED.into()),
        }
    }

    pub(super) fn play(&self) -> bool {
        play_wav(&self.bytes)
    }
}

fn u16_at(bytes: &[u8], at: usize) -> usize {
    u16::from_le_bytes([bytes[at], bytes[at + 1]]) as usize
}

fn u32_at(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize
}

fn valid_wav(bytes: &[u8]) -> bool {
    if !(44..=MAX_WAV).contains(&bytes.len())
        || &bytes[..4] != b"RIFF"
        || &bytes[8..12] != b"WAVE"
        || u32_at(bytes, 4) != bytes.len() - 8
    {
        return false;
    }
    let mut format = None;
    let mut data_size = None;
    let mut rest = &bytes[12..];
    while !rest.is_empty() {
        if rest.len() < 8 {
            return false;
        }
        let len = u32_at(rest, 4);
        if len > rest.len() - 8 || len + len % 2 > rest.len() - 8 {
            return false;
        }
        match &rest[..4] {
            b"fmt " if (16..=18).contains(&len) && format.is_none() => {
                let channels = u16_at(rest, 10);
                let sample_rate = u32_at(rest, 12);
                let byte_rate = u32_at(rest, 16);
                let align = u16_at(rest, 20);
                let bits = u16_at(rest, 22);
                if u16_at(rest, 8) != 1
                    || !(1..=2).contains(&channels)
                    || !(8_000..=48_000).contains(&sample_rate)
                    || !matches!(bits, 8 | 16)
                    || align != channels * bits / 8
                    || byte_rate != sample_rate * align
                {
                    return false;
                }
                format = Some((byte_rate, align));
            }
            b"data" if format.is_some() && data_size.is_none() => data_size = Some(len),
            b"fmt " | b"data" => return false,
            _ => {}
        }
        rest = &rest[8 + len + len % 2..];
    }

    matches!((format, data_size), (Some((rate, align)), Some(size)) if size > 0 && size % align == 0 && size <= rate * 10)
}

/// What a user-requested preview did. Nothing here detects an audio device: `requested`
/// only says Windows accepted the request (it is false for a silent sound scheme).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Preview {
    pub(super) enabled: bool,
    pub(super) custom: bool,
    pub(super) requested: bool,
}

impl Preview {
    /// The settings-screen preview. Same switch and same WAV as the completion notice;
    /// without a chosen file it asks Windows for its own notification sound. The notice
    /// path (`Sound::play`) is untouched, so a default toast never sounds twice.
    pub(super) fn run(enabled: bool, sound: Option<&Sound>) -> Self {
        Self::with(enabled, sound, play_wav, play_default_notification)
    }

    fn with(
        enabled: bool,
        sound: Option<&Sound>,
        custom: impl FnOnce(&[u8]) -> bool,
        default: impl FnOnce() -> bool,
    ) -> Self {
        let has_custom = sound.is_some();
        let requested = enabled
            && match sound {
                Some(sound) => custom(&sound.bytes),
                None => default(),
            };
        Self { enabled, custom: has_custom, requested }
    }
}

#[cfg(all(windows, not(test)))]
fn play_default_notification() -> bool {
    use windows::{
        core::w,
        Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT},
    };
    // The alias name is a static string, so nothing has to stay alive for the async
    // playback. With SND_NODEFAULT a silent scheme returns false instead of beeping.
    // A successful call replaces any earlier memory playback.
    unsafe { PlaySoundW(w!("Notification.Default"), None, SND_ALIAS | SND_NODEFAULT | SND_ASYNC) }
        .as_bool()
}

#[cfg(any(not(windows), test))]
fn play_default_notification() -> bool {
    false
}

#[cfg(all(windows, not(test)))]
fn play_wav(bytes: &[u8]) -> bool {
    use std::sync::Mutex;
    use windows::{
        core::PCWSTR,
        Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT},
    };

    // WinMM keeps the memory pointer for asynchronous playback. A successful next
    // call replaces that playback, so the previous buffer can then be released.
    static PLAYING: Mutex<Option<Vec<u8>>> = Mutex::new(None);
    let Ok(mut playing) = PLAYING.lock() else {
        return false;
    };
    let next = bytes.to_vec();
    let started = unsafe {
        PlaySoundW(
            PCWSTR(next.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    }
    .as_bool();
    if started {
        *playing = Some(next);
    }
    started
}

#[cfg(any(not(windows), test))]
fn play_wav(_bytes: &[u8]) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(samples: usize) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&((36 + samples) as u32).to_le_bytes());
        bytes.extend_from_slice(
            b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1F\0\0\x40\x1F\0\0\x01\0\x08\0data",
        );
        bytes.extend_from_slice(&(samples as u32).to_le_bytes());
        bytes.resize(44 + samples, 128);
        bytes
    }

    #[test]
    fn completion_sound_checks_format_and_limits() {
        assert!(valid_wav(&wav(8000)));
        assert!(!valid_wav(&wav(0)));
        assert!(!valid_wav(&wav(80_002)));
        let mut invalid = wav(8000);
        invalid[16] = 15;
        assert!(!valid_wav(&invalid));
    }

    #[test]
    fn completion_sound_preview_uses_wav_or_default_and_respects_switch() {
        use std::cell::Cell;
        let sound = Sound::decode("소리.wav".into(), &STANDARD.encode(wav(8000))).unwrap();
        let (wav_calls, default_calls) = (Cell::new(0), Cell::new(0));
        let play = |ok: bool| {
            let wav_calls = &wav_calls;
            move |bytes: &[u8]| {
                assert_eq!(bytes.len(), 8044);
                wav_calls.set(wav_calls.get() + 1);
                ok
            }
        };
        let default = |ok: bool| {
            let default_calls = &default_calls;
            move || {
                default_calls.set(default_calls.get() + 1);
                ok
            }
        };
        // chosen file: its own bytes, never the default alias
        assert_eq!(
            Preview::with(true, Some(&sound), play(true), default(true)),
            Preview { enabled: true, custom: true, requested: true }
        );
        assert_eq!((wav_calls.get(), default_calls.get()), (1, 0));
        // no file: the Windows notification alias, and a silent scheme reports false
        assert_eq!(
            Preview::with(true, None, play(true), default(false)),
            Preview { enabled: true, custom: false, requested: false }
        );
        assert_eq!((wav_calls.get(), default_calls.get()), (1, 1));
        // sound switched off: nothing is played in either case
        assert!(!Preview::with(false, Some(&sound), play(true), default(true)).requested);
        assert!(!Preview::with(false, None, play(true), default(true)).requested);
        assert_eq!((wav_calls.get(), default_calls.get()), (1, 1));
        // the test build never touches the audio device
        assert!(!Preview::run(true, None).requested);
    }

    #[test]
    fn completion_sound_replaces_only_valid_wav_and_resets() {
        let dir = std::env::temp_dir().join(format!("naru-notice-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        assert!(Sound::load(&dir).is_none());
        let audio = STANDARD.encode(wav(8000));
        Sound::save(&dir, "첫 소리.wav".into(), audio.clone()).unwrap();
        assert!(Sound::save(&dir, "다른.wav".into(), "bad".into()).is_err());
        assert_eq!(Sound::load(&dir).unwrap().name(), "첫 소리.wav");
        Sound::save(&dir, "다른.wav".into(), audio).unwrap();
        assert_eq!(Sound::load(&dir).unwrap().name(), "다른.wav");
        Sound::reset(&dir).unwrap();
        assert!(Sound::load(&dir).is_none());
        fs::remove_dir(dir).unwrap();
    }
}
