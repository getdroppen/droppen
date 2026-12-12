//! The container is read to its end: one `fmt `, one `data`, every chunk
//! inside the RIFF size and the RIFF size the file's, so a provider is sent
//! only the audio that was checked; and an upload is refused as soon as its
//! bytes say it is too long.

use super::*;

/// `wav` with `chunk` (its id and body) added at the end, the RIFF size
/// kept the file's.
fn with_chunk(mut wav: Vec<u8>, id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    wav.extend_from_slice(id);
    wav.extend_from_slice(&(body.len() as u32).to_le_bytes());
    wav.extend_from_slice(body);
    if body.len() % 2 == 1 {
        wav.push(0);
    }
    let riff = (wav.len() - 8) as u32;
    wav[4..8].copy_from_slice(&riff.to_le_bytes());
    wav
}

/// A short first `data` chunk and a second one of 121 s, the file under
/// [`MAX_AUDIO_BYTES`]: the length is not read off the first one alone.
#[test]
fn a_second_data_chunk_is_refused() {
    let second = vec![0; (121 * 32_000) as usize];
    let wav = with_chunk(voice_wav(900), b"data", &second);
    assert!(wav.len() < MAX_AUDIO_BYTES);
    assert_eq!(check_wav(&wav), Err(AudioRefusal::Format));
}

#[test]
fn a_second_format_chunk_is_refused() {
    let plain = voice_wav(1_000);
    let fmt = plain[12..36].to_vec();
    let mut twice = plain[..36].to_vec();
    twice.extend_from_slice(&fmt);
    twice.extend_from_slice(&plain[36..]);
    let riff = (twice.len() - 8) as u32;
    twice[4..8].copy_from_slice(&riff.to_le_bytes());
    assert_eq!(check_wav(&twice), Err(AudioRefusal::Format));
}

#[test]
fn the_riff_size_must_be_the_files() {
    let plain = voice_wav(1_000);
    // Bytes past the RIFF size: a chunk the RIFF size leaves out.
    let mut trailing = with_chunk(plain.clone(), b"data", &[0; 64]);
    trailing[4..8].copy_from_slice(&((plain.len() - 8) as u32).to_le_bytes());
    assert_eq!(check_wav(&trailing), Err(AudioRefusal::Format));
    // A RIFF size past the end of the file.
    let mut long = plain.clone();
    long[4..8].copy_from_slice(&((plain.len() - 8 + 2) as u32).to_le_bytes());
    assert_eq!(check_wav(&long), Err(AudioRefusal::Format));
    // Stray bytes at the end, the RIFF size counting them: no chunk header.
    let mut stray = plain;
    stray.extend_from_slice(&[1, 2, 3]);
    let riff = (stray.len() - 8) as u32;
    stray[4..8].copy_from_slice(&riff.to_le_bytes());
    assert_eq!(check_wav(&stray), Err(AudioRefusal::Format));
}

#[test]
fn a_chunk_after_the_samples_is_read_and_passed() {
    let wav = with_chunk(voice_wav(1_000), b"LIST", b"INFOabc");
    assert_eq!(check_wav(&wav), Ok(Duration::from_secs(1)));
}

/// The header of a recording that says 121 s, then a few samples: refused
/// before the rest is waited for.
#[test]
fn an_upload_whose_header_says_too_long_is_refused_at_once() {
    let mut header = voice_wav(0);
    header[40..44].copy_from_slice(&(121u32 * 32_000).to_le_bytes());
    let mut arriving = Arriving::default();
    assert_eq!(arriving.push(&header[..30]), Ok(()), "not yet");
    assert_eq!(arriving.push(&header[30..]), Err(AudioRefusal::TooLong));
}

#[test]
fn an_upload_past_the_cap_is_refused_at_the_byte() {
    let mut arriving = Arriving::default();
    let piece = vec![0; 64 * 1024];
    for _ in 0..MAX_AUDIO_BYTES / piece.len() {
        assert_eq!(arriving.push(&piece), Ok(()));
    }
    assert_eq!(arriving.push(&[0]), Err(AudioRefusal::TooLong));
}

#[test]
fn a_recording_that_arrives_in_pieces_is_taken_whole() {
    let wav = with_chunk(voice_wav(2_000), b"LIST", b"INFOx");
    let mut arriving = Arriving::default();
    for piece in wav.chunks(7) {
        assert_eq!(arriving.push(piece), Ok(()));
    }
    assert_eq!(arriving.into_bytes(), wav);

    let mut not_a_wav = Arriving::default();
    assert_eq!(not_a_wav.push(b"ID3\x04 some other file, judged when it is all in"), Ok(()));
}
