use super::*;
use crate::testing::voice_wav;

/// A WAV file of `data_len` bytes of samples, its `fmt ` fields as given.
fn wav_with(format: u16, channels: u16, rate: u32, bits: u16, data_len: u32) -> Vec<u8> {
    let block = channels * bits / 8;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&format.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    wav.extend_from_slice(&block.to_le_bytes());
    wav.extend_from_slice(&bits.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.resize(wav.len() + data_len as usize, 0);
    wav
}

#[test]
fn a_16k_mono_16_bit_wav_is_sent_with_its_length() {
    assert_eq!(check_wav(&voice_wav(1_500)), Ok(Duration::from_millis(1_500)));
    assert_eq!(check_wav(&wav_with(1, 1, 16_000, 16, 32_000)), Ok(Duration::from_secs(1)));
}

#[test]
fn every_other_format_is_unsupported() {
    for (what, wav) in [
        ("float", wav_with(3, 1, 16_000, 32, 64_000)),
        ("extensible", wav_with(0xFFFE, 1, 16_000, 16, 32_000)),
        ("stereo", wav_with(1, 2, 16_000, 16, 64_000)),
        ("44.1 kHz", wav_with(1, 1, 44_100, 16, 88_200)),
        ("8-bit", wav_with(1, 1, 16_000, 8, 16_000)),
        ("not RIFF", b"ID3\x04\x00\x00\x00\x00\x00\x00 not a wav at all".to_vec()),
        ("empty", Vec::new()),
    ] {
        assert_eq!(check_wav(&wav), Err(AudioRefusal::Format), "{what}");
    }
}

#[test]
fn a_file_that_lies_about_its_chunks_is_unsupported() {
    // The data chunk says more than the file holds.
    let mut short = voice_wav(1_000);
    short.truncate(short.len() - 10);
    assert_eq!(check_wav(&short), Err(AudioRefusal::Format));
    // Samples before any format.
    let mut no_fmt = b"RIFF\x00\x00\x00\x00WAVEdata".to_vec();
    no_fmt.extend_from_slice(&4u32.to_le_bytes());
    no_fmt.extend_from_slice(&[0; 4]);
    assert_eq!(check_wav(&no_fmt), Err(AudioRefusal::Format));
    // A chunk size that runs past the end of memory.
    let mut huge = voice_wav(1_000);
    huge[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(check_wav(&huge), Err(AudioRefusal::Format));
    // Half a sample.
    assert_eq!(check_wav(&wav_with(1, 1, 16_000, 16, 32_001)), Err(AudioRefusal::Format));
}

#[test]
fn chunks_a_writer_adds_are_skipped() {
    let plain = voice_wav(1_000);
    let mut listed = plain[..36].to_vec();
    listed.extend_from_slice(b"LIST");
    listed.extend_from_slice(&5u32.to_le_bytes());
    listed.extend_from_slice(b"INFOx\0"); // five bytes, padded to six
    listed.extend_from_slice(&plain[36..]);
    let riff = (listed.len() - 8) as u32;
    listed[4..8].copy_from_slice(&riff.to_le_bytes());
    assert_eq!(check_wav(&listed), Ok(Duration::from_secs(1)));
}

#[test]
fn the_length_is_held_to_two_minutes_and_a_tenth_of_a_second() {
    let max = (MAX_SECONDS * 32_000) as u32;
    assert_eq!(check_wav(&wav_with(1, 1, 16_000, 16, max)), Ok(Duration::from_secs(MAX_SECONDS)));
    assert_eq!(check_wav(&wav_with(1, 1, 16_000, 16, max + 2)), Err(AudioRefusal::TooLong));
    assert_eq!(check_wav(&voice_wav(MIN_MILLIS)), Ok(Duration::from_millis(MIN_MILLIS)));
    assert_eq!(check_wav(&voice_wav(MIN_MILLIS - 1)), Err(AudioRefusal::TooShort));
    assert_eq!(check_wav(&wav_with(1, 1, 16_000, 16, 0)), Err(AudioRefusal::TooShort));
}

#[test]
fn a_file_larger_than_the_cap_is_too_long_before_it_is_read() {
    let mut padded = voice_wav(1_000);
    padded.resize(MAX_AUDIO_BYTES + 1, 0);
    assert_eq!(check_wav(&padded), Err(AudioRefusal::TooLong));
}

#[test]
fn each_refusal_has_its_code() {
    assert_eq!(AudioRefusal::Missing.code().as_str(), "unsupported_audio");
    assert_eq!(AudioRefusal::Format.code().as_str(), "unsupported_audio");
    assert_eq!(AudioRefusal::TooLong.code().as_str(), "too_long");
    assert_eq!(AudioRefusal::TooShort.code().as_str(), "too_short");
}

mod container;
