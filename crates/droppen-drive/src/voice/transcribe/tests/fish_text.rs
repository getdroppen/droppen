//! Fish Audio transcript cleanup and diarization parameter tests.
//!
//! Covers synthetic responses matching Fish Audio's `POST /v1/asr` JSON shape:
//! leading speaker markers, multi-speaker turns with mixed whitespace, plain
//! transcripts without markers, ordinary `<` and `|` characters in speech,
//! and the `diarize=false` multipart field across Fish models.

use super::*;

#[tokio::test]
async fn fish_strips_leading_speaker_marker_from_pro_response() {
    let answer = json!({
        "text": "<|speaker:0|> The quick brown fox jumps over the lazy dog, then runs back home before the evening rain.",
        "duration": 4.958,
        "language": "English",
        "language_code": "en",
        "segments": []
    });
    let stub = Stub::answering(200, &answer.to_string(), &[]).await;
    let sent = provider(VoiceProviderKind::Fish, &stub.base(""), "transcribe-2-pro", Some("en-US"), KEY);
    assert_eq!(
        run(&sent, voice_wav(300)).await,
        Ok("The quick brown fox jumps over the lazy dog, then runs back home before the evening rain.".to_string())
    );
}

#[tokio::test]
async fn fish_strips_multiple_speaker_markers_and_collapses_turn_whitespace() {
    let cases = [
        (
            "spaced turns",
            json!({
                "text": "<|speaker:0|> Hello, how are you? <|speaker:1|> I'm doing well, thanks! <|speaker:2|> Good morning.",
                "duration": 5.2,
                "segments": []
            }),
            "Hello, how are you? I'm doing well, thanks! Good morning.",
        ),
        (
            "newlines and extra spaces between turns",
            json!({
                "text": "  <|speaker:0|>   First turn.\n\n  <|speaker:1|>\t  Second turn.\n<|speaker:0|>   Third turn.  ",
                "duration": 4.0,
                "segments": []
            }),
            "First turn. Second turn. Third turn.",
        ),
        (
            "adjacent turns with no spaces around markers",
            json!({
                "text": "<|speaker:0|>Hello!<|speaker:1|>Hi there!<|speaker:12|>Done.",
                "duration": 2.1,
                "segments": []
            }),
            "Hello! Hi there! Done.",
        ),
        (
            "consecutive markers before speech and trailing marker",
            json!({
                "text": "<|speaker:0|> <|speaker:1|> Spoken once <|endoftext|>",
                "duration": 1.4,
                "segments": []
            }),
            "Spoken once",
        ),
        (
            "only markers leaves empty transcript",
            json!({
                "text": "  <|speaker:0|>   ",
                "duration": 0.5,
                "segments": []
            }),
            "",
        ),
    ];

    for (label, answer, expected) in cases {
        let stub = Stub::answering(200, &answer.to_string(), &[]).await;
        let sent = provider(VoiceProviderKind::Fish, &stub.base(""), "transcribe-2-pro", None, KEY);
        assert_eq!(run(&sent, voice_wav(300)).await, Ok(expected.to_string()), "{label}");
    }
}

#[tokio::test]
async fn fish_joins_unspaced_cjk_and_kana_turns_without_inserting_spaces() {
    let cases = [
        (
            "Chinese leading marker",
            json!({
                "text": "<|speaker:0|>你好世界",
                "duration": 1.2,
                "segments": []
            }),
            "你好世界",
        ),
        (
            "Chinese multi-speaker turns",
            json!({
                "text": "<|speaker:0|>你好。<|speaker:1|>我很好",
                "duration": 2.3,
                "segments": []
            }),
            "你好。我很好",
        ),
        (
            "Chinese-English boundary keeps a space",
            json!({
                "text": "<|speaker:0|>你好<|speaker:1|>Hi",
                "duration": 1.5,
                "segments": []
            }),
            "你好 Hi",
        ),
        (
            "Japanese kana turns join directly",
            json!({
                "text": "<|speaker:0|>こんにちは<|speaker:1|>コーヒーをください",
                "duration": 2.4,
                "segments": []
            }),
            "こんにちはコーヒーをください",
        ),
        (
            "Korean Hangul turns keep a space",
            json!({
                "text": "<|speaker:0|>안녕하세요<|speaker:1|>반갑습니다",
                "duration": 2.0,
                "segments": []
            }),
            "안녕하세요 반갑습니다",
        ),
        (
            "fullwidth punctuation joins directly",
            json!({
                "text": "<|speaker:0|>你好！<|speaker:1|>好的",
                "duration": 1.6,
                "segments": []
            }),
            "你好！好的",
        ),
        (
            "CJK Extension A character joins directly",
            json!({
                "text": "<|speaker:0|>㐀<|speaker:1|>好",
                "duration": 1.1,
                "segments": []
            }),
            "㐀好",
        ),
        (
            "CJK Extension B character joins directly",
            json!({
                "text": "<|speaker:0|>𠮷<|speaker:1|>野",
                "duration": 1.1,
                "segments": []
            }),
            "𠮷野",
        ),
        (
            "halfwidth Hangul boundary keeps a space",
            json!({
                "text": "<|speaker:0|>\u{FFA1}<|speaker:1|>\u{FFA2}",
                "duration": 1.1,
                "segments": []
            }),
            "\u{FFA1} \u{FFA2}",
        ),
        (
            "CJK Compatibility Ideograph joins directly",
            json!({
                "text": "<|speaker:0|>\u{F900}<|speaker:1|>好",
                "duration": 1.1,
                "segments": []
            }),
            "\u{F900}好",
        ),
        (
            "Katakana Phonetic Extension joins directly",
            json!({
                "text": "<|speaker:0|>\u{31F0}<|speaker:1|>ア",
                "duration": 1.1,
                "segments": []
            }),
            "\u{31F0}ア",
        ),
        (
            "Tertiary Ideographic Plane character joins directly",
            json!({
                "text": "<|speaker:0|>\u{30000}<|speaker:1|>好",
                "duration": 1.1,
                "segments": []
            }),
            "\u{30000}好",
        ),
        (
            "fullwidth symbol in FFDD-FFEF joins directly",
            json!({
                "text": "<|speaker:0|>合计<|speaker:1|>\u{FFE5}",
                "duration": 1.1,
                "segments": []
            }),
            "合计\u{FFE5}",
        ),
    ];

    for (label, answer, expected) in cases {
        let stub = Stub::answering(200, &answer.to_string(), &[]).await;
        let sent = provider(VoiceProviderKind::Fish, &stub.base(""), "transcribe-2-pro", None, KEY);
        assert_eq!(run(&sent, voice_wav(300)).await, Ok(expected.to_string()), "{label}");
    }
}

#[tokio::test]
async fn fish_preserves_plain_transcript_without_markers() {
    let cases = [
        (
            "outer whitespace trimmed",
            json!({
                "text": "  Plain speech without any special markers.  ",
                "duration": 1.8,
                "segments": []
            }),
            "Plain speech without any special markers.",
        ),
        (
            "internal spaces and newlines preserved verbatim",
            json!({
                "text": "  First  line.\n\nSecond\t\tline.  ",
                "duration": 2.1,
                "segments": []
            }),
            "First  line.\n\nSecond\t\tline.",
        ),
    ];

    for (label, answer, expected) in cases {
        let stub = Stub::answering(200, &answer.to_string(), &[]).await;
        let sent = provider(VoiceProviderKind::Fish, &stub.base(""), "transcribe-2-pro", None, KEY);
        assert_eq!(run(&sent, voice_wav(300)).await, Ok(expected.to_string()), "{label}");
    }
}

#[tokio::test]
async fn fish_preserves_literal_angle_brackets_and_pipes_in_speech() {
    let cases = [
        (
            "comparison and pipe operators",
            json!({
                "text": "<|speaker:0|> Check a < b | c > d and run echo foo | grep bar",
                "duration": 3.1,
                "segments": []
            }),
            "Check a < b | c > d and run echo foo | grep bar",
        ),
        (
            "spaced or malformed delimiters stay intact",
            json!({
                "text": "<|speaker:0|> Keep <| spaced |> and <||> and <|unclosed and <tag>word</tag>",
                "duration": 3.4,
                "segments": []
            }),
            "Keep <| spaced |> and <||> and <|unclosed and <tag>word</tag>",
        ),
        (
            "no markers with literal angle brackets and pipes",
            json!({
                "text": "x < y | z > w and |a| < |b|",
                "duration": 2.0,
                "segments": []
            }),
            "x < y | z > w and |a| < |b|",
        ),
    ];

    for (label, answer, expected) in cases {
        let stub = Stub::answering(200, &answer.to_string(), &[]).await;
        let sent = provider(VoiceProviderKind::Fish, &stub.base(""), "transcribe-2-pro", None, KEY);
        assert_eq!(run(&sent, voice_wav(300)).await, Ok(expected.to_string()), "{label}");
    }
}

#[tokio::test]
async fn fish_sends_diarize_false_only_for_pro_models() {
    for (model, want_diarize) in [
        ("transcribe-2-pro", Some("false")),
        ("transcribe-1-pro", Some("false")),
        ("transcribe-1", None),
    ] {
        let stub = Stub::answering(200, r#"{"text":"ok","duration":0.3,"segments":[]}"#, &[]).await;
        let sent = provider(VoiceProviderKind::Fish, &stub.base(""), model, None, KEY);
        assert_eq!(run(&sent, voice_wav(300)).await, Ok("ok".to_string()), "{model}");
        let parts = parts(&stub.only());
        let diarize = parts.get("diarize").map(|part| String::from_utf8_lossy(&part.2).into_owned());
        assert_eq!(diarize.as_deref(), want_diarize, "{model}");
    }
}
