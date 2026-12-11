use droppen_accounts::quota::QuotaWindow;
use droppen_base::time::parse_iso_ms;

use crate::quota::parse_usage_json;

const MIXED_USAGE_JSON: &str = r#"{
  "conversation_id": "",
  "status": "SUCCESS",
  "command": {
    "name": "usage",
    "data": {
      "groups": [
        {
          "name": "Gemini Models",
          "buckets": [
            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.49, "reset_time": "2026-12-16T04:13:16Z"},
            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.52, "reset_time": "2026-12-11T06:53:08Z"}
          ]
        },
        {
          "name": "Claude and GPT models",
          "buckets": [
            {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 1},
            {"id": "3p-5h", "window": "5h", "remaining_fraction": 1}
          ]
        }
      ]
    }
  }
}"#;

#[test]
fn preserves_gemini_reset_times_and_keeps_omitted_buckets_none() {
    let windows = parse_usage_json(MIXED_USAGE_JSON).expect("valid mixed usage json");
    assert_eq!(windows.len(), 4);

    assert_eq!(windows[0].label, "weekly (Gemini)");
    assert_eq!(windows[0].remaining_percent, 49.0);
    assert_eq!(windows[0].resets_at.0.as_deref(), Some("2026-12-16T04:13:16Z"));
    assert!(parse_iso_ms("2026-12-16T04:13:16Z").is_some());

    assert_eq!(windows[1].label, "5h (Gemini)");
    assert_eq!(windows[1].remaining_percent, 52.0);
    assert_eq!(windows[1].resets_at.0.as_deref(), Some("2026-12-11T06:53:08Z"));
    assert!(parse_iso_ms("2026-12-11T06:53:08Z").is_some());

    assert_eq!(windows[2].label, "weekly (Claude & GPT)");
    assert_eq!(windows[2].remaining_percent, 100.0);
    assert_eq!(windows[2].resets_at.0, None, "omitted reset_time must stay None");

    assert_eq!(windows[3].label, "5h (Claude & GPT)");
    assert_eq!(windows[3].remaining_percent, 100.0);
    assert_eq!(windows[3].resets_at.0, None, "omitted reset_time must stay None");

    let encoded = serde_json::to_string(&windows).expect("serialize quota windows");
    let decoded: Vec<QuotaWindow> = serde_json::from_str(&encoded).expect("deserialize quota windows");
    assert_eq!(decoded[0].resets_at.0.as_deref(), Some("2026-12-16T04:13:16Z"));
    assert_eq!(decoded[1].resets_at.0.as_deref(), Some("2026-12-11T06:53:08Z"));
    assert_eq!(decoded[2].resets_at.0, None);
    assert_eq!(decoded[3].resets_at.0, None);
}
