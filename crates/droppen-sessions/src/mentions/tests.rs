use super::*;
use crate::loader::fingerprint_chain;
use crate::util::make_item;

#[test]
fn code_spans_and_bare_paths_are_both_candidates() {
    let candidates = candidate_paths("see `src/app.rs` and /etc/hosts, plus ./notes.md (and `not a path`)", no_citations);
    assert!(candidates.contains(&"src/app.rs".to_string()));
    assert!(candidates.contains(&"/etc/hosts".to_string()), "the trailing comma is trimmed");
    assert!(candidates.contains(&"./notes.md".to_string()));
    assert!(!candidates.iter().any(|c| c.contains(' ')), "a token with a space is not a path");
}

#[test]
fn a_bare_filename_needs_an_extension_to_count() {
    assert!(looks_pathy("README.md"));
    assert!(looks_pathy("a/b"));
    assert!(!looks_pathy("README"), "a bare word is prose, not a file");
    assert!(!looks_pathy(&"x".repeat(500)));
}

#[test]
fn nothing_outside_the_home_directory_resolves() {
    let home = Path::new("/home/me");
    assert_eq!(resolve_within_home(home, "~/notes.md", None), Some(PathBuf::from("/home/me/notes.md")));
    assert_eq!(
        resolve_within_home(home, "b.txt", Some(Path::new("/home/me/proj"))),
        Some(PathBuf::from("/home/me/proj/b.txt"))
    );
    assert_eq!(resolve_within_home(home, "/etc/passwd", None), None);
    assert_eq!(
        resolve_within_home(home, "../../etc/passwd", Some(Path::new("/home/me/proj"))),
        None,
        "a traversal out of $HOME is refused after normalisation"
    );
    assert_eq!(resolve_within_home(home, "b.txt", None), None, "a relative path needs a cwd");
}

#[tokio::test]
async fn only_existing_files_under_home_become_chips() {
    let home = tempfile::tempdir().expect("tempdir");
    let real = home.path().join("notes.md");
    std::fs::write(&real, "hi").expect("write");

    let mut items = vec![
        make_item(
            Role::Assistant,
            ItemKind::Text,
            &format!("wrote `{}` and `{}`", real.display(), home.path().join("ghost.md").display()),
            None,
        ),
        make_item(Role::User, ItemKind::Text, &format!("`{}`", real.display()), None),
    ];
    annotate_mentioned_files(home.path(), &mut items, None, no_citations).await;

    let files = items[0].files.as_ref().expect("one chip");
    assert_eq!(files.len(), 1, "the file that does not exist is not offered");
    assert_eq!(files[0].name, "notes.md");
    assert!(items[1].files.is_none(), "only assistant text is annotated");
}

#[tokio::test]
async fn one_message_carries_at_most_six_chips() {
    let home = tempfile::tempdir().expect("tempdir");
    let mut text = String::from("made:");
    for n in 0..10 {
        let path = home.path().join(format!("f{n}.txt"));
        std::fs::write(&path, "x").expect("write");
        text.push_str(&format!(" `{}`", path.display()));
    }
    let mut items = vec![make_item(Role::Assistant, ItemKind::Text, &text, None)];
    annotate_mentioned_files(home.path(), &mut items, None, no_citations).await;
    assert_eq!(items[0].files.as_ref().expect("chips").len(), MAX_FILES_PER_ITEM);
}

/// A transcript's items as its reader makes them, before the annotation:
/// a user turn, an assistant message naming `named`, and a reply.
fn naming(named: &Path) -> Vec<TranscriptItem> {
    vec![
        make_item(Role::User, ItemKind::Text, "write the report", None),
        make_item(Role::Assistant, ItemKind::Text, &format!("wrote `{}`", named.display()), None),
        make_item(Role::Assistant, ItemKind::Text, "anything else?", None),
    ]
}

async fn annotated(home: &Path, mut items: Vec<TranscriptItem>, cwd: Option<&str>) -> Vec<TranscriptItem> {
    annotate_mentioned_files(home, &mut items, cwd, no_citations).await;
    items
}

/// A file created or deleted between two parses of the same transcript
/// changes its chips, and not one fingerprint: the chain names what the
/// transcript wrote, which is also what it was before chips existed.
#[tokio::test]
async fn a_file_created_or_deleted_between_parses_moves_the_chips_not_the_chain() {
    let home = tempfile::tempdir().expect("tempdir");
    let report = home.path().join("report.md");
    let file = Path::new("/t/s.jsonl");
    let chain = fingerprint_chain(file, &naming(&report));

    let absent = annotated(home.path(), naming(&report), None).await;
    assert!(absent[1].files.is_none());
    assert_eq!(fingerprint_chain(file, &absent), chain);

    std::fs::write(&report, "hi").expect("write");
    let present = annotated(home.path(), naming(&report), None).await;
    let chips: Vec<&str> = present[1].files.iter().flatten().map(|file| file.name.as_str()).collect();
    assert_eq!(chips, ["report.md"], "the chip follows the file");
    assert_eq!(fingerprint_chain(file, &present), chain);
    let again = annotated(home.path(), absent.clone(), None).await;
    assert!(again[1].files.is_some());
    assert_eq!(fingerprint_chain(file, &again), chain, "a second annotation is left out too");

    std::fs::remove_file(&report).expect("remove");
    let deleted = annotated(home.path(), naming(&report), None).await;
    assert!(deleted[1].files.is_none(), "and goes with it");
    assert_eq!(fingerprint_chain(file, &deleted), chain);
}

/// The `stat` budget is spent newest-first, so which earlier mentions it
/// reaches depends on the files a newer message names: here six of them
/// existing gives an older message its chip. The chain does not move.
#[tokio::test]
async fn the_stat_budget_spent_differently_moves_no_fingerprint() {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(home.path().join("report.md"), "hi").expect("write");
    let drafts: Vec<String> = (0..MAX_STATS_PER_TRANSCRIPT).map(|n| format!("`d{n}.md`")).collect();
    let items = || {
        vec![
            make_item(Role::Assistant, ItemKind::Text, "wrote `report.md`", None),
            make_item(Role::Assistant, ItemKind::Text, &format!("drafts: {}", drafts.join(" ")), None),
        ]
    };
    let cwd = home.path().to_str();
    let file = Path::new("/t/s.jsonl");

    let spent = annotated(home.path(), items(), cwd).await;
    assert!(spent[1].files.is_none());
    assert!(spent[0].files.is_none(), "every stat went on the newer drafts");

    for n in 0..MAX_FILES_PER_ITEM {
        std::fs::write(home.path().join(format!("d{n}.md")), "x").expect("write");
    }
    let left = annotated(home.path(), items(), cwd).await;
    assert_eq!(left[1].files.as_ref().map(Vec::len), Some(MAX_FILES_PER_ITEM));
    assert_eq!(
        left[0].files.as_ref().map(Vec::len),
        Some(1),
        "six stats found six drafts; the older report got one too"
    );

    assert_eq!(fingerprint_chain(file, &left), fingerprint_chain(file, &spent));
    assert_eq!(fingerprint_chain(file, &left), fingerprint_chain(file, &items()));
}

/// In a long session where early messages mention more paths than the whole
/// `stat` budget, the newest messages still get their download chips — both
/// on a fresh parse and when appended incrementally.
#[tokio::test]
async fn newest_messages_still_get_chips_after_older_messages_exceed_budget() {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(home.path().join("early.md"), "old").expect("write");
    std::fs::write(home.path().join("latest.md"), "new").expect("write");
    let drafts: Vec<String> = (0..MAX_STATS_PER_TRANSCRIPT + 50).map(|n| format!("`~/gone{n}.md`")).collect();

    let mut mentions = Mentions::new();
    let mut log = ItemLog::new();
    log.push(make_item(Role::Assistant, ItemKind::Text, "see `~/early.md`", None));
    log.push(make_item(Role::Assistant, ItemKind::Text, &drafts.join(" "), None));
    mentions.annotate(home.path(), &mut log, None, no_citations).await;
    assert!(log.items()[0].files.is_none(), "early message sits behind the budget spender");

    let (items, _) = log.into_parts();
    let mut log = ItemLog::resume(items);
    log.push(make_item(Role::Assistant, ItemKind::Text, "wrote `~/latest.md`", None));
    mentions.annotate(home.path(), &mut log, None, no_citations).await;

    let mut whole: Vec<TranscriptItem> = log.items().iter().map(|item| item.as_transcribed().clone()).collect();
    annotate_mentioned_files(home.path(), &mut whole, None, no_citations).await;
    assert_eq!(whole[2].files.as_ref().map(Vec::len), Some(1), "newest message gets its chip");
    assert_eq!(log.items()[2].files, whole[2].files, "incremental matches fresh walk");
    assert_eq!(log.items()[0].files, whole[0].files);
}

/// Annotating a transcript's items a few at a time, as a parse that goes
/// on from an earlier one does, leaves every item as one walk of all of
/// them leaves it, a file written in between included.
#[tokio::test]
async fn annotating_on_from_where_the_last_walk_stopped_is_annotating_all_of_it() {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(home.path().join("a.md"), "a").expect("write");
    let texts = ["`~/a.md` and `~/b.md`", "nothing", "`~/b.md` again", "`~/a.md`"];
    let mut log = ItemLog::new();
    let mut mentions = Mentions::new();
    for (n, text) in texts.iter().enumerate() {
        log.push(make_item(Role::Assistant, ItemKind::Text, text, None));
        if n == 2 {
            std::fs::write(home.path().join("b.md"), "b").expect("write");
        }
        mentions.annotate(home.path(), &mut log, None, no_citations).await;
        let mut whole: Vec<TranscriptItem> = log.items().iter().map(|item| item.as_transcribed().clone()).collect();
        annotate_mentioned_files(home.path(), &mut whole, None, no_citations).await;
        let served: Vec<&TranscriptItem> = log.items().iter().map(|item| &**item).collect();
        assert_eq!(
            serde_json::to_value(served).expect("json"),
            serde_json::to_value(&whole).expect("json"),
            "after item {n}"
        );
    }
    assert_eq!(
        log.items()[0].files.as_ref().map(Vec::len),
        Some(2),
        "the file written later has its chip"
    );
}

/// Items taken out or put in below where the last walk stopped: a tool
/// call's row taken out and a message written in its place is walked
/// from there; a message moved along by a row put in ahead of it has the
/// walk start over. Either way, as one walk of all of them leaves them.
#[tokio::test]
async fn items_moved_below_the_last_walk_are_walked_as_a_whole_walk_would() {
    let home = tempfile::tempdir().expect("tempdir");
    for file in ["a.md", "b.md"] {
        std::fs::write(home.path().join(file), "x").expect("write");
    }
    let whole = |log: &ItemLog| {
        let items: Vec<TranscriptItem> = log.items().iter().map(|item| item.as_transcribed().clone()).collect();
        let home = home.path().to_path_buf();
        async move {
            let mut items = items;
            annotate_mentioned_files(&home, &mut items, None, no_citations).await;
            serde_json::to_value(items).expect("json")
        }
    };
    let served = |log: &ItemLog| serde_json::to_value(log.items().iter().map(|item| &**item).collect::<Vec<_>>()).expect("json");
    let said = |text: &str| make_item(Role::Assistant, ItemKind::Text, text, None);
    let tool = |text: &str| make_item(Role::Assistant, ItemKind::ToolUse, text, None);

    let mut mentions = Mentions::new();
    let mut log = ItemLog::new();
    log.push(said("`~/a.md`"));
    log.push(tool("cell"));
    mentions.annotate(home.path(), &mut log, None, no_citations).await;
    let (items, _) = log.into_parts();
    let mut log = ItemLog::resume(items);
    log.pop();
    log.push(said("`~/b.md`"));
    mentions.annotate(home.path(), &mut log, None, no_citations).await;
    assert_eq!(served(&log), whole(&log).await, "the row's place walked");
    assert_eq!(log.items()[1].files.as_ref().map(Vec::len), Some(1));

    let (items, _) = log.into_parts();
    let mut log = ItemLog::resume(items);
    log.insert(0, [said("`~/b.md` first")]);
    mentions.annotate(home.path(), &mut log, None, no_citations).await;
    assert_eq!(served(&log), whole(&log).await, "started over");
}

/// Where re-walking matters: a message that spent the whole budget gets a
/// newer message appended after it, which a newest-first walk looks at
/// first, with the budget whole — and an item inserted ahead of the spender
/// stays behind it, matching a fresh walk either way.
#[tokio::test]
async fn a_message_put_in_ahead_of_the_one_that_spent_the_budget_is_walked_with_it_whole() {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(home.path().join("notes.md"), "x").expect("write");
    let spender: Vec<String> = (0..MAX_STATS_PER_TRANSCRIPT + 100).map(|n| format!("`~/gone{n}.md`")).collect();
    let mut mentions = Mentions::new();
    let mut log = ItemLog::new();
    log.push(make_item(Role::Assistant, ItemKind::Text, &spender.join(" "), None));
    mentions.annotate(home.path(), &mut log, None, no_citations).await;

    let (items, _) = log.into_parts();
    let mut log = ItemLog::resume(items);
    log.insert(0, [make_item(Role::Assistant, ItemKind::Text, "see `~/notes.md`", None)]);
    log.push(make_item(Role::Assistant, ItemKind::Text, "latest `~/notes.md`", None));
    mentions.annotate(home.path(), &mut log, None, no_citations).await;
    let mut whole: Vec<TranscriptItem> = log.items().iter().map(|item| item.as_transcribed().clone()).collect();
    annotate_mentioned_files(home.path(), &mut whole, None, no_citations).await;
    assert_eq!(
        whole[2].files.as_ref().map(Vec::len),
        Some(1),
        "a newest-first walk chips the latest item"
    );
    assert_eq!(log.items()[2].files, whole[2].files, "and so does incremental annotation");
    assert_eq!(log.items()[0].files, whole[0].files);
}

/// A file the item already named keeps counting, as the transcript's own:
/// only the chip added beside it is left out.
#[tokio::test]
async fn a_file_the_item_already_named_stays_in_its_fingerprint() {
    let home = tempfile::tempdir().expect("tempdir");
    let report = home.path().join("report.md");
    std::fs::write(&report, "hi").expect("write");
    let named = |path: &str| {
        let mut items = naming(&report);
        items[1].files = Some(vec![FileRef {
            name: "draft.md".into(),
            path: path.into(),
        }]);
        items
    };
    let file = Path::new("/t/s.jsonl");

    let chipped = annotated(home.path(), named("/u/draft.md"), None).await;
    let files: Vec<&str> = chipped[1].files.iter().flatten().map(|file| file.name.as_str()).collect();
    assert_eq!(files, ["draft.md", "report.md"]);
    let kept: Vec<&str> = chipped[1]
        .as_transcribed()
        .files
        .iter()
        .flatten()
        .map(|file| file.name.as_str())
        .collect();
    assert_eq!(kept, ["draft.md"]);
    assert_eq!(fingerprint_chain(file, &chipped), fingerprint_chain(file, &named("/u/draft.md")));
    assert_ne!(
        fingerprint_chain(file, &chipped),
        fingerprint_chain(file, &named("/u/other.md")),
        "the file it named is the transcript's"
    );
}
