use super::*;

/// The frames the store announces, in order: what a feed client would hear.
#[derive(Default)]
struct Frames(std::sync::Mutex<Vec<String>>);

impl Frames {
    /// Every frame announced since the last call, decoded.
    fn drain(&self) -> Vec<Value> {
        std::mem::take(&mut *self.0.lock().unwrap())
            .iter()
            .map(|frame| serde_json::from_str(frame).expect("a JSON frame"))
            .collect()
    }
}

impl droppen_http::refresh::RefreshSink for Frames {
    fn request_refresh(&self, _expected: Option<(&dyn std::fmt::Display, &str)>) {}

    fn publish(&self, frame: String) {
        self.0.lock().unwrap().push(frame);
    }
}

/// A feed nobody listens to.
fn unheard() -> Refresh {
    Refresh::new(std::sync::Arc::new(Frames::default()))
}

/// A split of two leaves, `depth` levels deep.
fn nested_split(depth: u32) -> Value {
    if depth == 0 {
        return json!({ "type": "leaf", "id": "leaf", "content": { "kind": "terminal", "id": "t1" } });
    }
    json!({
        "type": "split",
        "id": format!("split-{depth}"),
        "direction": "row",
        "ratio": 0.5,
        "children": [nested_split(depth - 1), nested_split(depth - 1)],
    })
}

/// How many leaves a sanitized tree ended up with.
fn count_leaves(node: &Value) -> usize {
    match node.get("children").and_then(Value::as_array) {
        Some(children) => children.iter().map(count_leaves).sum(),
        None => 1,
    }
}

#[test]
fn a_missing_layout_becomes_one_empty_pane() {
    let unusable = [json!(null), json!("nonsense"), json!([1, 2])];
    for input in std::iter::once(None).chain(unusable.iter().map(Some)) {
        let layout = (input).sanitize_layout();
        assert_eq!(layout["type"], "leaf");
        assert_eq!(layout["content"], picker());
        assert_eq!(layout["id"].as_str().expect("id").len(), 36, "a fresh uuid stands in");
    }
}

#[test]
fn a_known_pane_kind_survives_and_an_unknown_one_does_not() {
    let tasks = (Some(&json!({
        "type": "leaf", "id": "tasks-1", "content": { "kind": "tasks", "id": "unused", "extra": "discard" },
    })))
    .sanitize_layout();
    assert_eq!(tasks["content"], json!({ "kind": "tasks" }));

    let layout = (Some(&json!({
        "type": "leaf",
        "id": "pane-1",
        "content": { "kind": "session", "source": "codex", "id": "abc" },
    })))
    .sanitize_layout();
    assert_eq!(layout["id"], "pane-1");
    assert_eq!(layout["content"], json!({ "kind": "session", "source": "codex", "id": "abc" }));

    // A kind this build has never heard of, and a known kind whose id is
    // unusable, both degrade rather than being stored as-is.
    for content in [
        json!({ "kind": "hologram", "id": "abc", "danger": "<script>" }),
        json!({ "kind": "session", "source": "gpt", "id": "abc" }),
        json!({ "kind": "terminal", "id": "" }),
        json!({ "kind": "chat", "chatKind": "api", "id": "x".repeat(MAX_CONTENT_ID + 1) }),
    ] {
        let layout = (Some(&json!({ "type": "leaf", "id": "p", "content": content }))).sanitize_layout();
        assert_eq!(layout["content"], picker(), "unrecognised content must not survive");
    }
}

#[test]
fn an_oversized_or_wrongly_typed_id_is_replaced() {
    let layout = (Some(&json!({ "type": "leaf", "id": 7 }))).sanitize_layout();
    assert_ne!(layout["id"], 7);
    assert_eq!(layout["id"].as_str().expect("id").len(), 36);

    let long = "x".repeat(MAX_LEAF_ID + 1);
    let layout = (Some(&json!({ "type": "leaf", "id": long }))).sanitize_layout();
    assert_eq!(layout["id"].as_str().expect("id").len(), 36);

    let exact = "x".repeat(MAX_LEAF_ID);
    let layout = (Some(&json!({ "type": "leaf", "id": exact.clone() }))).sanitize_layout();
    assert_eq!(layout["id"], exact, "the cap itself is allowed");
}

#[test]
fn the_leaf_budget_bounds_an_arbitrarily_deep_tree() {
    // Four levels of splits is 16 leaves; the budget allows six.
    let layout = (Some(&nested_split(4))).sanitize_layout();
    assert!(
        count_leaves(&layout) <= MAX_LEAVES as usize,
        "a client tree must not be able to outgrow the budget"
    );
    // The cost model is one slot per split, so five splits fit in six slots.
    assert_eq!(count_leaves(&layout), 6);
}

#[test]
fn a_split_missing_two_children_collapses_to_a_leaf() {
    let layout = (Some(&json!({
        "type": "split",
        "id": "s",
        "children": [{ "type": "leaf", "id": "a" }],
    })))
    .sanitize_layout();
    assert_eq!(layout["type"], "leaf");
    assert_eq!(layout["id"], "s");
}

#[test]
fn the_ratio_is_clamped_and_the_direction_defaulted() {
    let split = |ratio: Value, direction: Value| {
        (Some(&json!({
            "type": "split",
            "id": "s",
            "ratio": ratio,
            "direction": direction,
            "children": [{ "type": "leaf" }, { "type": "leaf" }],
        })))
        .sanitize_layout()
    };

    assert_eq!(split(json!(0.0), json!("row"))["ratio"], 0.1);
    assert_eq!(split(json!(1.0e9), json!("row"))["ratio"], 0.9);
    assert_eq!(split(json!(-3), json!("row"))["ratio"], 0.1);
    assert_eq!(split(json!(0.42), json!("column"))["ratio"], 0.42);
    assert_eq!(
        split(json!("half"), json!("row"))["ratio"],
        0.5,
        "a non-number falls back to an even split"
    );
    assert_eq!(split(json!(0.5), json!("column"))["direction"], "column");
    assert_eq!(split(json!(0.5), json!("diagonal"))["direction"], "row", "an unknown direction is a row");
}

#[test]
fn a_title_is_trimmed_capped_and_defaulted() {
    assert_eq!(sanitize_title(Some("  named  "), "screen 1"), "named");
    assert_eq!(sanitize_title(Some("   "), "screen 1"), "screen 1", "a blank title is no title");
    assert_eq!(sanitize_title(None, "screen 3"), "screen 3");
    let long = "x".repeat(MAX_TITLE + 40);
    assert_eq!(sanitize_title(Some(&long), "screen 1").chars().count(), MAX_TITLE);
}

#[test]
fn emoji_validation_preserves_whole_graphemes_and_rejects_text_or_multiple_icons() {
    for emoji in ["🐙", "🛠️", "👩🏽‍💻", "👨‍👩‍👧‍👦", "🇯🇵", "1️⃣", "#️⃣", "🏳️‍🌈"] {
        assert_eq!(parse_emoji(&format!("  {emoji}  ")), Ok(Some(emoji.to_string())));
    }
    assert_eq!(parse_emoji(" \n "), Ok(None));
    for invalid in ["work", "1", "#", "🇯", "🐙🚀", "🐙 work", "🐙\n🚀", "<script>"] {
        assert!(parse_emoji(invalid).is_err(), "{invalid:?}");
    }
    assert!(parse_emoji(&format!("🐙{}", "\u{FE0F}".repeat(MAX_EMOJI))).is_err());
}

#[test]
fn missing_or_invalid_stored_emoji_keeps_the_screen_with_its_default_icon() {
    for emoji in [json!(null), json!(""), json!(42), json!("🐙🚀"), json!("not an emoji")] {
        let screen = (&json!({ "id": "work", "title": "Work", "emoji": emoji })).screen_at(0);
        assert_eq!(screen.id, "work");
        assert_eq!(screen.title, "Work");
        assert!(screen.emoji.is_none());
    }
    assert!((&json!({ "id": "legacy" })).screen_at(0).emoji.is_none());
}

/// One `screens` row exactly as an older build left it: a payload the
/// sanitizer has not touched, at the ordinal given.
fn seed_payload(paths: &Paths, id: &str, ordinal: i64, body: &str) {
    droppen_instance::db::at(paths.instance_db())
        .write(|tx| tx.execute("INSERT INTO screens (id, ordinal, payload) VALUES (?1, ?2, ?3)", (id, ordinal, body)))
        .expect("seed a row");
}

/// A stored row that will not parse costs itself, not the list. Rows are
/// read exactly where they were written; there is no file left to be
/// lenient about.
#[tokio::test]
async fn a_corrupt_row_costs_only_itself() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    seed_payload(&paths, "truncated", 0, "{\"id\":");
    seed_payload(&paths, "empty", 1, "");
    seed_payload(&paths, "good", 2, &screen("good").payload());

    let screens = store.read().await;
    assert_eq!(ids(&screens), vec!["good"], "a row that will not parse is dropped");
}

/// A `screens.json` written in place is truncated by a crash mid-write, and
/// a reader that turns a truncated file into an empty list loses every
/// layout at once rather than one. A transaction has no such window;
/// nothing opens `screens.json`.
#[tokio::test]
async fn a_save_writes_only_the_table() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    let screen = Screen {
        id: "screen-1".into(),
        title: "work".into(),
        emoji: Optional(None),
        layout: AnyValue((Some(&json!({ "type": "leaf", "id": "l1", "content": { "kind": "terminal", "id": "t1" } }))).sanitize_layout()),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        revision: 1,
    };
    seed(&paths, std::slice::from_ref(&screen)).await;
    let file = paths.instance_dir().join("screens.json");
    assert!(!file.exists(), "a save writes the table and creates no file");
    assert!(!file.with_extension("json.tmp").exists());

    let screens = store.read().await;
    assert_eq!(screens.len(), 1, "the layouts are in the database");
    assert_eq!(screens[0], screen);

    // And the next save leaves the table as the only place a layout lives.
    store
        .update(
            &unheard(),
            "screen-1",
            ScreenUpdate {
                title: Some("again".to_string()).into(),
                ..patch(1)
            },
        )
        .await
        .expect("save again");
    assert_eq!(store.read().await[0].title, "again");
    assert!(!file.exists(), "a save never creates a file");
    assert!(
        !paths.config_dir().join("screens.json").exists(),
        "and nothing is written to the shared config directory either"
    );
}

/// The instance's `screens.json` is not read. A CLI install that booted
/// 0.2.125 (which copied the shared file in) but never opened the web app
/// still has that copy beside the database, and it seeds nothing: the list
/// starts empty and the file is left exactly where it was found.
#[tokio::test]
async fn an_instance_screens_file_seeds_nothing() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    let file = paths.instance_dir().join("screens.json");
    std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
    std::fs::write(&file, r#"{"version":1,"screens":[{"id":"from-the-file","title":"work"}]}"#)
        .expect("what an install that booted 0.2.125 but never opened the SPA still has");

    assert!(store.read().await.is_empty(), "the file seeds nothing");
    assert_eq!(
        std::fs::read_to_string(&file).expect("read"),
        r#"{"version":1,"screens":[{"id":"from-the-file","title":"work"}]}"#,
        "and it is left exactly as it was found"
    );
}

/// A second connection to the same file sees what the first committed —
/// which is the whole claim a store makes about surviving a restart.
#[tokio::test]
async fn a_layout_survives_the_database_being_reopened() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    seed(
        &paths,
        &[Screen {
            id: "screen-1".into(),
            title: "work".into(),
            emoji: Some("👩🏽‍💻".to_string()).into(),
            layout: AnyValue(json!({ "type": "leaf", "id": "tasks-1", "content": { "kind": "tasks" } })),
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            revision: 4,
        }],
    )
    .await;

    let reopened = droppen_instance::db::Db::open(paths.instance_db());
    let (stored, revision): (Value, i64) = reopened
        .read(|conn| {
            conn.query_row("SELECT payload, revision FROM screens", [], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
        })
        .map(|(payload, revision)| (serde_json::from_str::<Value>(&payload).expect("payload"), revision))
        .expect("the row is there for anyone who opens the file");
    assert_eq!(stored["title"], "work");
    assert_eq!(stored["emoji"], "👩🏽‍💻");
    assert_eq!(stored["layout"]["content"], json!({ "kind": "tasks" }));
    assert_eq!(revision, 4);
    let screens = store.read().await;
    assert_eq!(screens[0].emoji.as_deref(), Some("👩🏽‍💻"));
    assert_eq!(screens[0].revision, 4);
    assert_eq!(screens[0].layout.0["content"], json!({ "kind": "tasks" }));
}

/// A row written by an older build may be missing fields; each one is
/// filled in on read rather than costing the screen.
#[tokio::test]
async fn a_screen_missing_its_metadata_is_filled_in_by_position() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    seed_payload(&paths, "a", 0, r#"{"id":"a"}"#);
    seed_payload(&paths, "b", 1, r#"{"id":"b","title":"named","createdAt":"then","updatedAt":"then"}"#);

    let screens = store.read().await;
    assert_eq!(screens.len(), 2);
    assert_eq!(screens[0].title, "screen 1", "a missing title is numbered by position");
    assert!(screens[0].emoji.is_none(), "a screen with no icon keeps the default one");
    assert_eq!(screens[0].layout.0["content"], json!({ "kind": "picker" }));
    assert!(screens[0].created_at.ends_with('Z'), "a missing timestamp becomes now");
    assert_eq!(screens[1].title, "named");
    assert_eq!(screens[1].created_at, "then");
}

#[test]
fn an_explicit_null_layout_is_told_apart_from_an_absent_one() {
    let absent: ScreenUpdate = serde_json::from_str(r#"{"baseRevision":1,"title":"x"}"#).expect("decode");
    assert_eq!(absent.layout, Optional(None));

    let explicit: ScreenUpdate = serde_json::from_str(r#"{"baseRevision":1,"layout":null}"#).expect("decode");
    assert_eq!(
        explicit.layout,
        Optional(Some(AnyValue(Value::Null))),
        "a supplied null resets the layout"
    );
}

/// A save that does not say what it was based on is not a save this server
/// can check, so it is not taken.
#[test]
fn a_patch_without_a_base_revision_does_not_decode() {
    let error = serde_json::from_str::<ScreenUpdate>(r#"{"layout":{"type":"leaf"}}"#).expect_err("refused");
    assert!(error.to_string().contains("baseRevision"), "{error}");
}

/// A row written by an older build still holds browser leaves. The web
/// renders one as a picker; the server must not *rewrite* it as one, because
/// the next save would put the degraded tree back in the row.
#[tokio::test]
async fn a_legacy_browser_leaf_round_trips_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(dir.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    let layout = json!({
        "type": "split",
        "id": "s1",
        "direction": "row",
        "ratio": 0.5,
        "children": [
            { "type": "leaf", "id": "l1", "content": { "kind": "browser", "id": "tab-7" } },
            { "type": "leaf", "id": "l2", "content": { "kind": "terminal", "id": "t1" } },
        ],
    });
    let seeded = json!({
        "id": "screen-1",
        "title": "work",
        "layout": layout,
        "createdAt": "2026-01-01T00:00:00.000Z",
        "updatedAt": "2026-01-01T00:00:00.000Z",
    });
    seed_payload(&paths, "screen-1", 0, &seeded.to_string());

    let screens = store.read().await;
    assert_eq!(screens.len(), 1);
    assert_eq!(screens[0].layout.0, layout, "the browser leaf must survive the sanitizer");

    let saved = store
        .update(
            &unheard(),
            "screen-1",
            ScreenUpdate {
                layout: Optional(Some(screens[0].layout.clone())),
                ..patch(screens[0].revision)
            },
        )
        .await
        .expect("save");
    assert_eq!(saved.layout.0, layout);
    let round_tripped = store.read().await;
    assert_eq!(round_tripped[0].layout.0, layout, "and survive a save");
}

/// Everything the server does not recognise still degrades.
#[test]
fn a_browser_leaf_without_an_id_is_still_an_empty_slot() {
    assert_eq!(PaneContent::sanitize(Some(&json!({ "kind": "browser" }))).to_value(), picker());
    assert_eq!(PaneContent::sanitize(Some(&json!({ "kind": "gopher", "id": "x" }))).to_value(), picker());
}

// ---- two devices, one layout --------------------------------------

/// Rows exactly as given, one each, at the revisions they carry — the
/// shape a build that predates this one leaves behind.
async fn seed(paths: &Paths, screens: &[Screen]) {
    let db = droppen_instance::db::at(paths.instance_db());
    db.write(|tx| {
        for (ordinal, screen) in screens.iter().enumerate() {
            tx.execute(
                "INSERT OR REPLACE INTO screens (id, ordinal, payload, revision) VALUES (?1, ?2, ?3, ?4)",
                (&screen.id, ordinal as i64, screen.payload(), screen.revision as i64),
            )?;
        }
        Ok(())
    })
    .expect("seed");
}

/// A screen called `id`, with one empty pane, never edited.
fn screen(id: &str) -> Screen {
    Screen {
        id: id.into(),
        title: id.into(),
        emoji: Optional(None),
        layout: AnyValue(picker_leaf()),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        revision: 1,
    }
}

/// A patch that changes nothing, made against `base`.
fn patch(base: u64) -> ScreenUpdate {
    ScreenUpdate {
        base_revision: base,
        ..ScreenUpdate::default()
    }
}

/// A one-leaf layout showing terminal `id`.
fn terminal(id: &str) -> AnyValue {
    AnyValue(json!({ "type": "leaf", "id": "pane", "content": { "kind": "terminal", "id": id } }))
}

fn ids(screens: &[Screen]) -> Vec<&str> {
    screens.iter().map(|screen| screen.id.as_str()).collect()
}

/// The phone and the laptop both open revision 1. The laptop saves first;
/// the phone's save, still based on 1, must not land on top of it — it is
/// refused, and told what the screen now is so it can adopt it.
#[tokio::test]
async fn a_save_bumps_the_revision_and_a_stale_base_is_refused_with_the_current_screen() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    let feed = unheard();
    let created = store.create(&feed, ScreenCreate::default()).await.expect("create");
    assert_eq!(created.revision, 1);

    let laptop = store
        .update(
            &feed,
            &created.id,
            ScreenUpdate {
                layout: Optional(Some(terminal("laptop"))),
                ..patch(1)
            },
        )
        .await
        .expect("the first save lands");
    assert_eq!(laptop.revision, 2, "a successful write moves the revision on");

    let refused = store
        .update(
            &feed,
            &created.id,
            ScreenUpdate {
                layout: Optional(Some(terminal("phone"))),
                ..patch(1)
            },
        )
        .await
        .expect_err("a save based on a replaced revision is refused");
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(refused.body()["error"], "revision_conflict");
    let current: Screen = serde_json::from_value(refused.body()["screen"].clone()).expect("the current screen");
    assert_eq!(current, laptop, "the 409 carries the screen exactly as it now is");

    let stored = store.read().await;
    assert_eq!(stored[0].layout.0["content"]["id"], "laptop", "the refused save wrote nothing");
    assert_eq!(stored[0].revision, 2);

    // Adopting what the 409 said and saving again is the way through.
    let phone = store
        .update(
            &feed,
            &created.id,
            ScreenUpdate {
                layout: Optional(Some(terminal("phone"))),
                ..patch(current.revision)
            },
        )
        .await
        .expect("a save based on the current revision lands");
    assert_eq!(phone.revision, 3);

    // A rename or an icon change is a write too, and numbered as one.
    let renamed = store
        .update(
            &feed,
            &created.id,
            ScreenUpdate {
                title: Some("renamed".to_string()).into(),
                ..patch(3)
            },
        )
        .await
        .expect("rename");
    assert_eq!((renamed.revision, renamed.title.as_str()), (4, "renamed"));
    assert_eq!(renamed.layout.0["content"]["id"], "phone", "an omitted layout is left alone");

    let missing = store.update(&feed, "nope", patch(1)).await.expect_err("no such screen");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

/// Create and delete must not read the whole list outside the transaction
/// and write it all back: two of them at once would restore whichever list
/// was read last, and one device's screen would be gone.
#[tokio::test]
async fn interleaved_creates_and_deletes_from_two_devices_keep_each_others_rows() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    let feed = unheard();
    seed(&paths, &[screen("a"), screen("b")]).await;

    // The laptop deletes `a` while the phone creates a screen; neither has
    // seen the other's change and neither names a list revision.
    let (deleted, created) = tokio::join!(
        store.delete(&feed, "a", None),
        store.create(
            &feed,
            ScreenCreate {
                title: Some("phone".to_string()).into(),
                ..Default::default()
            }
        ),
    );
    deleted.expect("delete");
    let created = created.expect("create");
    assert_eq!(ids(&store.read().await), vec!["b", created.id.as_str()]);

    // Many devices creating at once: every one of them gets a row.
    let made = futures_util::future::join_all((0..8).map(|_| store.create(&feed, ScreenCreate::default()))).await;
    let made: Vec<Screen> = made.into_iter().map(|made| made.expect("create")).collect();
    let stored = store.read().await;
    assert_eq!(stored.len(), 10);
    for screen in &made {
        assert!(stored.iter().any(|stored| stored.id == screen.id), "{} survived", screen.id);
    }

    // Deleting one screen leaves every other row exactly as it was.
    let before: Vec<Screen> = stored.iter().filter(|screen| screen.id != "b").cloned().collect();
    store.delete(&feed, "b", None).await.expect("delete b");
    assert_eq!(store.read().await, before);
    let gone = store.delete(&feed, "b", None).await.expect_err("already gone");
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
}

/// A reorder from a device that has not seen a screen another one just made
/// moves what it names and keeps the rest, rather than dropping it.
#[tokio::test]
async fn a_reorder_from_a_device_that_missed_a_create_keeps_the_new_screen() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    let feed = unheard();
    seed(&paths, &[screen("a"), screen("b"), screen("c")]).await;

    let (reordered, created) = tokio::join!(
        store.reorder(
            &feed,
            ScreenOrder {
                ids: vec!["c".into(), "a".into(), "b".into()],
                ..Default::default()
            }
        ),
        store.create(&feed, ScreenCreate::default()),
    );
    reordered.expect("reorder");
    let created = created.expect("create");
    let stored = store.read().await;
    assert_eq!(stored.len(), 4, "nobody's screen was lost");
    let order: Vec<&str> = ids(&stored).into_iter().filter(|id| *id != created.id).collect();
    assert_eq!(order, vec!["c", "a", "b"]);

    // Unknown and repeated ids are ignored; unnamed screens follow in order.
    let list = store
        .reorder(
            &feed,
            ScreenOrder {
                ids: vec!["b".into(), "ghost".into(), "b".into()],
                ..Default::default()
            },
        )
        .await
        .expect("reorder");
    let mut expected = vec!["b", "c", "a"];
    let tail: Vec<&str> = ids(&stored).into_iter().filter(|id| !["a", "b", "c"].contains(id)).collect();
    expected.extend(tail);
    assert_eq!(ids(&list.screens), expected);
    assert_eq!(ids(&store.read().await), expected, "and it is what the store now says");
    assert!(
        list.screens.iter().all(|screen| screen.revision == 1),
        "a move is not an edit to any screen"
    );
}

/// `baseListRevision` is optional, and when it is given and stale the
/// operation does nothing and answers with the list as it is now.
#[tokio::test]
async fn a_stale_list_revision_refuses_create_delete_and_reorder_with_the_current_list() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    let feed = unheard();
    assert_eq!(store.read_list().await.list_revision, 1, "an untouched list is at revision 1");

    let first = store
        .create(
            &feed,
            ScreenCreate {
                base_list_revision: Optional(Some(1)),
                ..Default::default()
            },
        )
        .await
        .expect("a current base is accepted");
    let list = store.read_list().await;
    assert_eq!(list.list_revision, 2);

    let check = |error: ApiError, what: &str| {
        assert_eq!(error.status(), StatusCode::CONFLICT, "{what}");
        assert_eq!(error.body()["error"], "list_revision_conflict", "{what}");
        assert_eq!(error.body()["listRevision"], 2, "{what}");
        let screens: Vec<Screen> = serde_json::from_value(error.body()["screens"].clone()).expect("the current list");
        assert_eq!(ids(&screens), vec![first.id.as_str()], "{what}");
    };
    check(
        store
            .create(
                &feed,
                ScreenCreate {
                    base_list_revision: Optional(Some(1)),
                    ..Default::default()
                },
            )
            .await
            .expect_err("stale create"),
        "create",
    );
    check(store.delete(&feed, &first.id, Some(1)).await.expect_err("stale delete"), "delete");
    check(
        store
            .reorder(
                &feed,
                ScreenOrder {
                    ids: vec![first.id.clone()],
                    base_list_revision: Optional(Some(1)),
                },
            )
            .await
            .expect_err("stale reorder"),
        "reorder",
    );
    assert_eq!(store.read_list().await, list, "a refused list operation changes nothing");

    // A layout save does not move the list revision; only membership and
    // order do.
    store
        .update(
            &feed,
            &first.id,
            ScreenUpdate {
                layout: Optional(Some(terminal("t"))),
                ..patch(1)
            },
        )
        .await
        .expect("save");
    assert_eq!(store.read_list().await.list_revision, 2);
    store.delete(&feed, &first.id, Some(2)).await.expect("a current base is accepted");
    assert_eq!(store.read_list().await.list_revision, 3);
}

/// Every successful write tells the global feed, so another device's open
/// copy learns to look again without waiting for a poll; a refused one
/// tells nobody, because nothing changed.
#[tokio::test]
async fn every_write_is_announced_on_the_global_feed() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    let frames = std::sync::Arc::new(Frames::default());
    let feed = Refresh::new(frames.clone());

    let a = store.create(&feed, ScreenCreate::default()).await.expect("create a");
    assert_eq!(
        frames.drain(),
        vec![
            json!({ "type": "screens:changed", "id": a.id, "revision": 1 }),
            json!({ "type": "screens:list", "listRevision": 2 }),
        ]
    );
    let b = store.create(&feed, ScreenCreate::default()).await.expect("create b");
    frames.drain();

    store
        .update(
            &feed,
            &a.id,
            ScreenUpdate {
                layout: Optional(Some(terminal("t"))),
                ..patch(1)
            },
        )
        .await
        .expect("save");
    assert_eq!(frames.drain(), vec![json!({ "type": "screens:changed", "id": a.id, "revision": 2 })]);

    store.update(&feed, &a.id, patch(1)).await.expect_err("stale");
    store
        .reorder(
            &feed,
            ScreenOrder {
                ids: vec![a.id.clone(), b.id.clone()],
                ..Default::default()
            },
        )
        .await
        .expect("an order that is already so");
    assert_eq!(frames.drain(), Vec::<Value>::new(), "a refusal or a no-op announces nothing");

    store
        .reorder(
            &feed,
            ScreenOrder {
                ids: vec![b.id.clone(), a.id.clone()],
                ..Default::default()
            },
        )
        .await
        .expect("reorder");
    assert_eq!(frames.drain(), vec![json!({ "type": "screens:list", "listRevision": 4 })]);

    store.delete(&feed, &a.id, None).await.expect("delete");
    assert_eq!(
        frames.drain(),
        vec![
            json!({ "type": "screens:changed", "id": a.id, "revision": 3, "deleted": true }),
            json!({ "type": "screens:list", "listRevision": 5 }),
        ]
    );
}

/// A database the previous release left — the `screens` table without the
/// `revision` column — gains it on open, with every layout it held at 1 and
/// saveable against that.
#[tokio::test]
async fn a_database_without_the_revision_column_reads_every_screen_at_revision_one() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = ScreenStore::of(&paths);
    std::fs::create_dir_all(paths.instance_db().parent().expect("parent")).expect("instance dir");
    {
        let conn = Connection::open(paths.instance_db()).expect("open");
        for step in &droppen_instance::db::SCHEMA[..7] {
            conn.execute_batch(step).expect("a step the previous release shipped");
        }
        conn.pragma_update(None, "user_version", 7).expect("version");
        for (ordinal, id) in ["old-1", "old-2"].into_iter().enumerate() {
            conn.execute(
                "INSERT INTO screens (id, ordinal, payload) VALUES (?1, ?2, ?3)",
                (id, ordinal as i64, screen(id).payload()),
            )
            .expect("a row the previous release wrote");
        }
    }

    let list = store.read_list().await;
    assert_eq!(ids(&list.screens), vec!["old-1", "old-2"], "the migration moved nothing");
    assert!(list.screens.iter().all(|screen| screen.revision == 1));
    assert_eq!(list.list_revision, 1);

    let saved = store
        .update(
            &unheard(),
            "old-2",
            ScreenUpdate {
                layout: Optional(Some(terminal("t"))),
                ..patch(1)
            },
        )
        .await
        .expect("a save against revision 1");
    assert_eq!(saved.revision, 2);
}

#[test]
fn the_merged_order_puts_named_screens_first_and_keeps_the_rest() {
    let existing: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
    let order = |wanted: &[&str]| merged_order(&existing, &wanted.iter().map(|id| id.to_string()).collect::<Vec<_>>());
    assert_eq!(order(&["c", "a"]), ["c", "a", "b", "d"]);
    assert_eq!(order(&[]), existing);
    assert_eq!(order(&["x", "d", "d"]), ["d", "a", "b", "c"]);
}
