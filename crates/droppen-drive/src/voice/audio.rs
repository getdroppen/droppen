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
/// `WAVE` file whose RIFF size is the file's, with one `fmt ` chunk saying
/// PCM (format 1), one channel, 16 kHz, 16 bits, then one `data` chunk, and
/// every chunk whole inside the file. A second `fmt ` or `data` chunk, or
/// bytes past the RIFF size, are refused: what a provider decodes is the
/// audio checked here.
pub fn check_wav(wav: &[u8]) -> Result<Duration, AudioRefusal> {
    if wav.len() > MAX_AUDIO_BYTES {
        return Err(AudioRefusal::TooLong);
    }
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err(AudioRefusal::Format);
    }
    // The RIFF size counts every byte after its own field.
    if u64::from(u32_le(&wav[4..8])) + 8 != wav.len() as u64 {
        return Err(AudioRefusal::Format);
    }
    let mut format_seen = false;
    let mut data = None;
    let mut at = 12;
    while at < wav.len() {
        let header = wav.get(at..at + 8).ok_or(AudioRefusal::Format)?;
        let size = u32_le(&header[4..8]) as usize;
        let start = at + 8;
        let end = start.checked_add(size).ok_or(AudioRefusal::Format)?;
        let body = wav.get(start..end).ok_or(AudioRefusal::Format)?;
        match &header[0..4] {
            b"fmt " if format_seen || !pcm_16k_mono(body) => return Err(AudioRefusal::Format),
            b"fmt " => format_seen = true,
            // The samples come once, after the format, or the file is not read.
            b"data" if !format_seen || data.is_some() => return Err(AudioRefusal::Format),
            b"data" => data = Some(body.len() as u64),
            _ => {}
        }
        // Chunks are padded to an even length; the last one's pad may be left off.
        at = end + (size & 1);
    }
    duration_of(data.ok_or(AudioRefusal::Format)?)
}

/// A recording read as it arrives: refused as soon as the bytes in say it
/// is too long, before the rest is waited for. [`check_wav`] judges the
/// whole once it is in.
#[derive(Debug, Default)]
pub(super) struct Arriving {
    wav: Vec<u8>,
    /// Where the next chunk header starts, once the RIFF header is in;
    /// `usize::MAX` once it is known not to be one.
    next_chunk: usize,
}

impl Arriving {
    /// Take `bytes` more: refused once the file is past [`MAX_AUDIO_BYTES`],
    /// or once a `data` chunk header says more than [`MAX_SECONDS`].
    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<(), AudioRefusal> {
        if self.wav.len() + bytes.len() > MAX_AUDIO_BYTES {
            return Err(AudioRefusal::TooLong);
        }
        self.wav.extend_from_slice(bytes);
        if self.next_chunk == 0 {
            if self.wav.len() < 12 {
                return Ok(());
            }
            let riff = &self.wav[0..4] == b"RIFF" && &self.wav[8..12] == b"WAVE";
            // Not a WAV file: [`check_wav`] says so once it is all in.
            self.next_chunk = if riff { 12 } else { usize::MAX };
        }
        while let Some(header) = self.wav.get(self.next_chunk..self.next_chunk.saturating_add(8)) {
            let size = u32_le(&header[4..8]);
            if &header[0..4] == b"data" && u64::from(size) > MAX_DATA_BYTES {
                return Err(AudioRefusal::TooLong);
            }
            self.next_chunk = self.next_chunk.saturating_add(8 + size as usize + (size & 1) as usize);
        }
        Ok(())
    }

    /// The bytes taken.
    pub(super) fn into_bytes(self) -> Vec<u8> {
        self.wav
    }
}

/// The little-endian `u32` of four bytes.
fn u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Whether a `fmt ` chunk says 16 kHz mono 16-bit PCM.
fn pcm_16k_mono(fmt: &[u8]) -> bool {
    let Some(fmt) = fmt.get(0..16) else {
        return false;
    };
    let u16_at = |i: usize| u16::from_le_bytes([fmt[i], fmt[i + 1]]);
    let u32_at = |i: usize| u32_le(&fmt[i..i + 4]);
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
