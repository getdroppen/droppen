//! What a recording must be before it is sent anywhere: a WAV file of 16 kHz
//! mono 16-bit PCM, the one format every provider takes, between
//! [`MIN_MILLIS`] and [`MAX_SECONDS`] long. The browser records in it; this
//! server checks and never converts.

use std::time::Duration;

use super::transcribe::TranscribeCode;

/// The longest recording sent.
pub const MAX_SECONDS: u64 = 120;
/// The shortest recording sent, in milliseconds: anything shorter holds no word.
pub const MIN_MILLIS: u64 = 100;
/// Samples per second.
const SAMPLE_RATE: u32 = 16_000;
/// Bytes per sample (16-bit, one channel).
const BLOCK_ALIGN: u16 = 2;
/// Bytes per second of audio.
const BYTE_RATE: u32 = SAMPLE_RATE * BLOCK_ALIGN as u32;
/// The most bytes of samples a recording may hold.
const MAX_DATA_BYTES: u64 = MAX_SECONDS * BYTE_RATE as u64;
/// The largest file taken: [`MAX_SECONDS`] of samples and room for the
/// header and the chunks a writer may add (`LIST`, `fact`).
pub const MAX_AUDIO_BYTES: usize = 4 * 1024 * 1024;

/// Why a recording is not sent, with the code a client words it by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AudioRefusal {
    /// No `audio` part in the request.
    #[error("send the recording as the `audio` part of a multipart/form-data body")]
    Missing,
    /// Not a WAV file this server reads.
    #[error("the recording must be a WAV file of 16 kHz mono 16-bit PCM")]
    Format,
    /// Longer than [`MAX_SECONDS`], or larger than [`MAX_AUDIO_BYTES`].
    #[error("the recording must be at most {} seconds long", MAX_SECONDS)]
    TooLong,
    /// Shorter than [`MIN_MILLIS`].
    #[error("the recording must be at least {} milliseconds long", MIN_MILLIS)]
    TooShort,
}

impl AudioRefusal {
    /// The code a client acts on: one of the transcription's own.
    pub const fn code(self) -> TranscribeCode {
        match self {
            Self::Missing | Self::Format => TranscribeCode::UnsupportedAudio,
            Self::TooLong => TranscribeCode::TooLong,
            Self::TooShort => TranscribeCode::TooShort,
        }
    }
}

/// How long the recording `wav` is, if it is one this server sends: a RIFF
/// `WAVE` file whose `fmt ` chunk says PCM (format 1), one channel, 16 kHz,
/// 16 bits, and whose `data` chunk lies whole inside the file.
pub fn check_wav(wav: &[u8]) -> Result<Duration, AudioRefusal> {
    if wav.len() > MAX_AUDIO_BYTES {
        return Err(AudioRefusal::TooLong);
    }
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err(AudioRefusal::Format);
    }
    let mut format_ok = false;
    let mut at = 12;
    while let Some(header) = wav.get(at..at + 8) {
        let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let start = at + 8;
        let body = wav
            .get(start..start.checked_add(size).ok_or(AudioRefusal::Format)?)
            .ok_or(AudioRefusal::Format)?;
        match &header[0..4] {
            b"fmt " => format_ok = pcm_16k_mono(body),
            // The samples come after the format, or the file is not read.
            b"data" if !format_ok => return Err(AudioRefusal::Format),
            b"data" => return duration_of(body.len() as u64),
            _ => {}
        }
        // Chunks are padded to an even length.
        at = start + size + (size & 1);
    }
    Err(AudioRefusal::Format)
}

/// Whether a `fmt ` chunk says 16 kHz mono 16-bit PCM.
fn pcm_16k_mono(fmt: &[u8]) -> bool {
    let Some(fmt) = fmt.get(0..16) else {
        return false;
    };
    let u16_at = |i: usize| u16::from_le_bytes([fmt[i], fmt[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([fmt[i], fmt[i + 1], fmt[i + 2], fmt[i + 3]]);
    u16_at(0) == 1 && u16_at(2) == 1 && u32_at(4) == SAMPLE_RATE && u32_at(8) == BYTE_RATE && u16_at(12) == BLOCK_ALIGN && u16_at(14) == 16
}

/// The length of `bytes` of samples, if it is one sent.
fn duration_of(bytes: u64) -> Result<Duration, AudioRefusal> {
    if !bytes.is_multiple_of(u64::from(BLOCK_ALIGN)) {
        return Err(AudioRefusal::Format);
    }
    if bytes > MAX_DATA_BYTES {
        return Err(AudioRefusal::TooLong);
    }
    let millis = bytes * 1000 / u64::from(BYTE_RATE);
    if millis < MIN_MILLIS {
        return Err(AudioRefusal::TooShort);
    }
    Ok(Duration::from_millis(millis))
}

#[cfg(test)]
mod tests;
