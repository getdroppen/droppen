use droppen_instance::paths::Paths;
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::util::TranscriptItem;

use super::{parse_transcript, read_acp_context, read_cli_choice, read_latest_header, valid_id, AcpResumable};

#[tokio::test]
async fn resumable_parse_matches_whole_parse_across_deltas_and_refines() {
    let dir = std::env::temp_dir().join(format!("droppen-acp-resume-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tempdir");
    let path = dir.join("sess.jsonl");
    let paths = Paths::new(dir.clone());

    let chunks = [
        "{\"type\":\"session\",\"id\":\"s1\",\"agent\":\"agy\",\"agentSessionId\":\"a1\",\"cwd\":\"/tmp\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
             {\"type\":\"user\",\"text\":\"hi\",\"images\":[],\"files\":[],\"timestamp\":\"2026-01-01T00:00:01Z\"}\n\
             {\"type\":\"delta\",\"kind\":\"text\",\"text\":\"Hel\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n",
        "{\"type\":\"delta\",\"kind\":\"text\",\"text\":\"lo!\",\"timestamp\":\"2026-01-01T00:00:03Z\"}\n",
        "{\"type\":\"assistant\",\"text\":\"Hello!\",\"timestamp\":\"2026-01-01T00:00:04Z\"}\n\
             {\"type\":\"tool_call\",\"id\":\"c1\",\"title\":\"Read\",\"kind\":\"read\",\"timestamp\":\"2026-01-01T00:00:05Z\"}\n",
        "{\"type\":\"tool_call\",\"id\":\"c1\",\"title\":\"Read main.rs\",\"kind\":\"read\",\"input\":{\"toolSummary\":\"Read main.rs\"},\"refine\":true,\"timestamp\":\"2026-01-01T00:00:06Z\"}\n\
             {\"type\":\"tool_result\",\"id\":\"c1\",\"status\":\"completed\",\"output\":\"fn main() {}\",\"timestamp\":\"2026-01-01T00:00:07Z\"}\n\
             {\"type\":\"turn_end\",\"stopReason\":\"end_turn\",\"timestamp\":\"2026-01-01T00:00:08Z\"}\n",
    ];

    let mut content = String::new();
    let mut prev: Option<Resumed> = None;
    for chunk in chunks {
        content.push_str(chunk);
        tokio::fs::write(&path, &content).await.expect("write");

        let resumed = match prev.take() {
            None => {
                let lines = ResumableLines::open(&path).await.expect("open");
                AcpResumable.read(&paths, &path, lines).await.expect("read")
            }
            Some(last) => {
                let lines = ResumableLines::reopen(&path, &last.point, droppen_sessions::resume::READ_ON_MAX)
                    .await
                    .expect("reopen io")
                    .expect("reopen match");
                AcpResumable
                    .resume(&paths, &path, lines, last.items, last.state)
                    .await
                    .expect("resume io")
                    .expect("resume some")
            }
        };
        let whole = parse_transcript(&path).await.expect("whole parse");
        let resumed_items: Vec<TranscriptItem> = resumed.items.iter().map(|i| (**i).clone()).collect();
        assert_eq!(
            serde_json::to_value(&resumed_items).unwrap(),
            serde_json::to_value(&whole).unwrap()
        );
        prev = Some(resumed);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn valid_id_rejects_traversal_and_accepts_uuids() {
    assert!(valid_id("11111111-2222-3333-4444-555555555555"));
    assert!(!valid_id(""));
    assert!(!valid_id("../etc/passwd"));
    assert!(!valid_id("has/slash"));
    assert!(!valid_id("has space"));
}

#[tokio::test]
async fn latest_header_tracks_session_switch_and_reads_choice_and_context() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("sess.jsonl");
    let content = "\
{\"type\":\"session\",\"id\":\"s1\",\"agent\":\"agy\",\"agentSessionId\":\"a1\",\"cwd\":\"/work\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
not valid json line that must be skipped\n\
{\"type\":\"config\",\"model\":\"gemini-2.5-pro\",\"effort\":\"high\",\"permission\":\"auto\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
{\"type\":\"usage\",\"used\":12000,\"size\":200000,\"timestamp\":\"2026-01-01T00:00:01Z\"}\n\
{\"type\":\"session_switch\",\"agentSessionId\":\"a2\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n\
{\"type\":\"config\",\"model\":\"claude-sonnet-4-6\",\"effort\":\"medium\",\"permission\":\"plan\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n";
    tokio::fs::write(&path, content).await.expect("write");

    let header = read_latest_header(&path).await.expect("header");
    assert_eq!(header.agent_session_id.as_deref(), Some("a2"));
    assert_eq!(header.cwd.as_deref(), Some("/work"));

    let choice = read_cli_choice(&path).await.expect("cli choice");
    assert_eq!(choice.model.0.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(choice.effort.0.as_deref(), Some("medium"));
    assert_eq!(choice.permission.0.as_deref(), Some("plan"));

    let ctx = read_acp_context(&path).await.expect("context usage");
    assert_eq!(ctx.tokens, 12000);
    assert_eq!(ctx.window, Some(200000));
}
