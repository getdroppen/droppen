use super::*;
use crate::testing::{host, installed_host, package_bytes};
use droppen_http::config::PluginSettings;
use serde_json::json;

/// The frames a host publishes, in order: what a feed client would hear.
#[derive(Default)]
struct Frames(Mutex<std::collections::VecDeque<String>>);

impl Frames {
    /// The oldest frame not yet read.
    fn next(&self) -> String {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).pop_front().expect("a frame")
    }
}

impl droppen_http::refresh::RefreshSink for Frames {
    fn request_refresh(&self, _expected: Option<(&dyn std::fmt::Display, &str)>) {}

    fn publish(&self, frame: String) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(frame);
    }
}

#[test]
fn installing_switches_a_plugin_on_and_announces_it() {
    let dir = tempfile::tempdir().unwrap();
    let feed = Arc::new(Frames::default());
    let plugins = host(dir.path(), PluginSettings::default(), Some(Refresh::new(feed.clone())));
    let status = plugins.install(&package_bytes("tasks", "0.1.0"), Some("ada")).unwrap();
    assert!(status.enabled && status.compatible && !status.forced);
    assert_eq!(status.version.to_string(), "0.1.0");
    assert!(status.build.starts_with("0.1.0-") && status.build.len() == 18);
    let entry = status.entry.expect("an enabled plugin has an entry");
    assert_eq!(entry, format!("/plugins/{}/tasks/{}/dist/index.js", status_key(&plugins), status.build));
    assert_eq!(status.aliases, ["/tasks"]);
    assert_eq!(status.permissions, [droppen_plugin_sdk::Permission::Storage]);
    let decision = plugins.decision("tasks").unwrap();
    assert_eq!(
        (decision.enabled, decision.by.as_deref(), decision.reason),
        (true, Some("ada"), DecisionReason::Install)
    );

    let frame: serde_json::Value = serde_json::from_str(&feed.next()).unwrap();
    assert_eq!(frame["type"], "plugins");
    assert_eq!(frame["plugins"][0]["build"], json!(status.build));
    assert_eq!(frame["plugins"][0]["entry"], json!(entry));
}

/// The key the status handed out, read back from the database rather than
/// from the struct under test.
fn status_key(plugins: &Plugins) -> String {
    let entry = plugins.status_of("tasks").and_then(|status| status.entry).expect("an entry");
    entry.strip_prefix("/plugins/").unwrap().split('/').next().unwrap().to_string()
}

#[test]
fn the_capability_key_is_made_once_and_is_stable_for_the_instance() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = installed_host(dir.path(), &["tasks"], PluginSettings::default(), None);
    assert_eq!(status_key(&plugins), status_key(&plugins), "the same key twice");
    let first = status_key(&plugins);
    assert_eq!(first.len(), 32);
    assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));

    // Another process — the CLI, or a restarted server — reads the same row.
    let other = Plugins::new(
        plugins.instance_dir(),
        plugins.instance_dir().join("state.db"),
        &PluginSettings::default(),
        None,
    );
    assert_eq!(status_key(&other), first, "the key survives the process");
}

#[test]
fn a_plugin_that_is_off_has_no_entry_and_one_that_is_on_has_it() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = installed_host(dir.path(), &["tasks"], PluginSettings::default(), None);
    plugins.set_enabled("tasks", false, None, DecisionReason::Settings).unwrap();
    let status = plugins.status_of("tasks").unwrap();
    assert!(!status.enabled && status.entry.is_none(), "off: no URL to load");
    assert_eq!(status.reason.as_deref(), Some("turned off on this instance"));
    plugins.set_enabled("tasks", true, None, DecisionReason::Settings).unwrap();
    assert!(plugins.status_of("tasks").unwrap().entry.is_some());
}

#[test]
fn an_instance_with_nothing_installed_has_nothing_and_touches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = host(dir.path(), PluginSettings::default(), None);
    assert!(plugins.status().is_empty());
    assert!(matches!(plugins.get("tasks", "state"), Err(PluginError::NotFound(_))));
    assert!(matches!(
        plugins.set_enabled("tasks", true, None, DecisionReason::Settings),
        Err(PluginError::NotFound(_))
    ));
    assert!(matches!(
        plugins.set_cloud("tasks", true, None, DecisionReason::Settings),
        Err(PluginError::NotFound(_))
    ));
    assert!(!dir.path().join("instances").exists(), "not even the instance database");
}

#[test]
fn the_droppen_app_switch_is_off_until_set_and_every_change_is_announced() {
    let dir = tempfile::tempdir().unwrap();
    let feed = Arc::new(Frames::default());
    let plugins = host(dir.path(), PluginSettings::default(), Some(Refresh::new(feed.clone())));
    let status = plugins.install(&package_bytes("tasks", "0.1.0"), Some("ada")).unwrap();
    assert!(status.enabled && !status.cloud, "an install shows nothing on droppen.app");
    assert!(plugins.cloud_decision("tasks").is_none(), "and decides nothing about it");
    let frame: serde_json::Value = serde_json::from_str(&feed.next()).unwrap();
    assert_eq!(frame["plugins"][0]["cloud"], json!(false));

    let status = plugins.set_cloud("tasks", true, Some("ada"), DecisionReason::Settings).unwrap();
    assert!(status.cloud && status.enabled && status.entry.is_some());
    let decision = plugins.cloud_decision("tasks").unwrap();
    assert_eq!(
        (decision.shown, decision.by.as_deref(), decision.reason),
        (true, Some("ada"), DecisionReason::Settings)
    );
    assert_eq!(
        plugins.decision("tasks").unwrap().reason,
        DecisionReason::Install,
        "the on/off decision is its own row"
    );
    let raw = feed.next();
    assert_eq!(
        &*raw,
        format!(r#"{{"type":"plugins","plugins":{}}}"#, serde_json::to_string(&plugins.status()).unwrap())
    );
    let frame: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(frame["plugins"][0]["cloud"], json!(true));

    // Another process (the CLI) reads and writes the same row.
    let other = host(dir.path(), PluginSettings::default(), None);
    assert!(other.status_of("tasks").unwrap().cloud);
    other.set_cloud("tasks", false, None, DecisionReason::Cli).unwrap();
    assert!(!plugins.status_of("tasks").unwrap().cloud, "seen at the next call");

    // Switching the plugin off leaves the droppen.app decision as it was.
    plugins.set_cloud("tasks", true, None, DecisionReason::Settings).unwrap();
    let frame: serde_json::Value = serde_json::from_str(&feed.next()).unwrap();
    assert_eq!(frame["plugins"][0]["cloud"], json!(true));
    let status = plugins.set_enabled("tasks", false, None, DecisionReason::Settings).unwrap();
    assert!(!status.enabled && status.cloud, "kept for when the plugin is on again");
}

#[test]
fn the_droppen_app_switch_is_refused_only_for_an_unknown_plugin_or_a_bridged_caller() {
    let dir = tempfile::tempdir().unwrap();
    let config = PluginSettings {
        enable: Some("notes".into()),
        disable: Some("clock".into()),
    };
    let plugins = installed_host(dir.path(), &["notes", "clock"], config, None);
    assert!(matches!(
        plugins.set_cloud("tasks", true, None, DecisionReason::Settings),
        Err(PluginError::NotFound(_))
    ));
    assert!(plugins.cloud_decision("tasks").is_none());
    for id in ["notes", "clock"] {
        let status = plugins
            .set_cloud(id, true, None, DecisionReason::Settings)
            .expect("the configuration pins on or off, not this");
        assert!(status.forced && status.cloud, "{id}");
    }
    assert!(!plugins.status_of("clock").unwrap().enabled, "pinned off stays off");
    assert!(!plugins.dir("clock").exists(), "and the switch made no store for it");
    assert!(matches!(
        plugins.set_cloud("notes", false, Some("cloud:device-1"), DecisionReason::Settings),
        Err(PluginError::NotFound(_))
    ));
    assert!(plugins.status_of("notes").unwrap().cloud, "a bridged caller changed nothing");
}

#[test]
fn the_droppen_app_switch_outlives_an_upgrade_and_an_uninstall() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = installed_host(dir.path(), &["notes"], PluginSettings::default(), None);
    plugins.set_cloud("notes", true, Some("ada"), DecisionReason::Settings).unwrap();
    let upgraded = plugins.install(&package_bytes("notes", "0.2.0"), None).unwrap();
    assert!(upgraded.cloud, "an upgrade keeps it");
    plugins.uninstall("notes").unwrap();
    assert!(plugins.cloud_decision("notes").unwrap().shown, "an uninstall keeps it");
    let reinstalled = plugins.install(&package_bytes("notes", "0.1.0"), None).unwrap();
    assert!(reinstalled.cloud, "and a later install finds it");
    assert_eq!(
        plugins.cloud_decision("notes").unwrap().by.as_deref(),
        Some("ada"),
        "an install writes no droppen.app decision of its own"
    );
}

#[test]
fn a_disabled_plugin_never_makes_a_store_and_a_switch_is_seen_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let feed = Arc::new(Frames::default());
    let plugins = installed_host(dir.path(), &["notes"], PluginSettings::default(), None);
    plugins.set_enabled("notes", false, Some("ada"), DecisionReason::Settings).unwrap();
    let switched = installed_host(dir.path(), &[], PluginSettings::default(), Some(Refresh::new(feed.clone())));
    // The same instance directory, the switch the first host wrote.
    let store = switched.store_path("notes");
    assert!(matches!(switched.get("notes", "state"), Err(PluginError::Disabled { .. })));
    assert!(matches!(switched.list("notes", ""), Err(PluginError::Disabled { .. })));
    assert!(
        !store.exists() && !switched.dir("notes").exists(),
        "nothing on disk for a plugin that is off"
    );

    let status = switched.set_enabled("notes", true, Some("ada"), DecisionReason::Settings).unwrap();
    assert!(status.enabled);
    let raw = feed.next();
    // The frame's bytes: its type first, then the list as the route writes it.
    assert_eq!(
        &*raw,
        format!(r#"{{"type":"plugins","plugins":{}}}"#, serde_json::to_string(&switched.status()).unwrap())
    );
    let frame: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(frame["type"], "plugins");
    assert_eq!(frame["plugins"][0]["enabled"], json!(true));
    let decision = switched.decision("notes").unwrap();
    assert_eq!((decision.by.as_deref(), decision.reason), (Some("ada"), DecisionReason::Settings));

    assert!(matches!(
        switched.get("notes", "state"),
        Err(PluginError::Store(StoreError::DocNotFound(_)))
    ));
    let doc = switched
        .put(
            "notes",
            "state",
            PutDoc {
                expected_revision: None,
                value: json!({"n": 1}),
            },
            Some("ada"),
        )
        .unwrap();
    assert_eq!(doc.revision, 1);
    let raw = feed.next();
    assert_eq!(&*raw, r#"{"type":"plugin-doc","plugin":"notes","name":"state","revision":1}"#);
    let frame: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(frame, json!({"type": "plugin-doc", "plugin": "notes", "name": "state", "revision": 1}));
    assert!(store.exists());

    // Another process (the CLI) turns it off: the next call sees it.
    let other = host(dir.path(), PluginSettings::default(), None);
    other.set_enabled("notes", false, None, DecisionReason::Cli).unwrap();
    assert!(matches!(switched.get("notes", "state"), Err(PluginError::Disabled { .. })));
}

#[test]
fn a_forced_plugin_cannot_be_switched_and_disable_wins() {
    let dir = tempfile::tempdir().unwrap();
    let config = PluginSettings {
        enable: Some("notes,clock".into()),
        disable: Some("clock".into()),
    };
    let plugins = installed_host(dir.path(), &["notes", "clock"], config, None);
    assert!(matches!(
        plugins.set_enabled("notes", false, None, DecisionReason::Settings),
        Err(PluginError::Forced(_))
    ));
    let status = plugins.status();
    assert_eq!(
        status.iter().map(|status| status.id.as_str()).collect::<Vec<_>>(),
        ["clock", "notes"],
        "by id"
    );
    assert!(!status[0].enabled && status[0].forced);
    assert!(status[0].entry.is_none());
    assert!(status[1].enabled && status[1].forced);
    assert!(status[1].entry.is_some(), "a forced-on plugin is served");
    assert!(matches!(plugins.require_enabled("clock"), Err(PluginError::Disabled { .. })));
}

#[test]
fn an_install_pinned_off_by_configuration_stays_off() {
    let dir = tempfile::tempdir().unwrap();
    let config = PluginSettings {
        enable: None,
        disable: Some("notes".into()),
    };
    let plugins = installed_host(dir.path(), &["notes"], config, None);
    let status = plugins.status_of("notes").unwrap();
    assert!(!status.enabled && status.forced && status.entry.is_none());
    assert!(plugins.decision("notes").is_none(), "a pinned plugin's install records no decision");
}

#[test]
fn a_reinstall_keeps_the_store_and_an_uninstall_keeps_store_and_switch() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = installed_host(dir.path(), &["notes"], PluginSettings::default(), None);
    plugins
        .put(
            "notes",
            "state",
            PutDoc {
                expected_revision: None,
                value: json!(1),
            },
            None,
        )
        .unwrap();
    plugins.install(&package_bytes("notes", "0.2.0"), None).unwrap();
    assert_eq!(plugins.get("notes", "state").unwrap().value, json!(1), "a reinstall keeps the documents");
    plugins.set_enabled("notes", false, None, DecisionReason::Settings).unwrap();
    plugins.uninstall("notes").unwrap();
    assert!(!plugins.package_dir("notes").exists());
    assert!(plugins.store_path("notes").exists(), "uninstall removes the package only");
    assert_eq!(plugins.decision("notes").unwrap().enabled, false, "and keeps the switch");
    assert!(matches!(plugins.uninstall("notes"), Err(PluginError::Install(InstallError::NotFound(_)))));
}

#[test]
fn the_asset_route_answers_only_for_this_key_build_switch_and_package() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = installed_host(dir.path(), &["tasks"], PluginSettings::default(), None);
    let status = plugins.status_of("tasks").unwrap();
    let key = status_key(&plugins);
    let build = status.build.clone();
    let url = status.entry.unwrap();
    let path = url
        .strip_prefix(&format!("/plugins/{key}/tasks/{build}/"))
        .expect("the entry URL")
        .to_string();
    assert_eq!(path, "dist/index.js");

    let asset = plugins.asset(&key, "tasks", &build, &path).expect("the entry");
    assert_eq!(asset.content_type, "text/javascript");
    assert_eq!(asset.bytes, b"export default {};\n");
    assert_eq!(
        plugins.asset(&key, "tasks", &build, "dist/page-abc.js").unwrap().content_type,
        "text/javascript"
    );
    assert_eq!(
        plugins.asset(&key, "tasks", &build, "package.json").unwrap().content_type,
        "application/json"
    );

    let wrong = "0".repeat(32);
    assert!(plugins.asset(&wrong, "tasks", &build, &path).is_none(), "wrong key");
    assert!(plugins.asset(&key, "notes", &build, &path).is_none(), "unknown id");
    assert!(plugins.asset(&key, "tasks", "0.1.0-000000000000", &path).is_none(), "old build");
    for bad in [
        "../package.json",
        "dist/../package.json",
        "/etc/passwd",
        "",
        "dist//index.js",
        "dist\\index.js",
    ] {
        assert!(plugins.asset(&key, "tasks", &build, bad).is_none(), "{bad:?}");
    }
    assert!(plugins.asset(&key, "tasks", &build, "dist").is_none(), "a directory");
    assert!(
        plugins.asset(&key, "tasks", &build, "dist/missing.js").is_none(),
        "a file that is not there"
    );
    for record in [".droppen-install.json", ".DROPPEN-INSTALL.JSON", "dist/.droppen-install.json"] {
        assert!(plugins.asset(&key, "tasks", &build, record).is_none(), "the install record: {record}");
    }

    plugins.set_enabled("tasks", false, None, DecisionReason::Settings).unwrap();
    assert!(plugins.asset(&key, "tasks", &build, &path).is_none(), "a plugin that is off");
}

/// The record is the host's, not the package's: a Unicode case alias (APFS
/// folds `ſ` to `s`) and a hard link under another name are both the same
/// file, and both must be refused.
#[test]
fn the_install_record_is_refused_under_any_alias_of_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = installed_host(dir.path(), &["tasks"], PluginSettings::default(), None);
    let status = plugins.status_of("tasks").unwrap();
    let key = status_key(&plugins);
    let package = plugins.package_dir("tasks");

    assert!(
        plugins.asset(&key, "tasks", &status.build, ".droppen-inſtall.json").is_none(),
        "a Unicode case alias, on a filesystem that folds it"
    );
    // Every filesystem: the same file under another name.
    std::fs::hard_link(package.join(install::RECORD_FILE), package.join("dist/record-alias.json")).unwrap();
    assert!(
        plugins.asset(&key, "tasks", &status.build, "dist/record-alias.json").is_none(),
        "a hard link to the record"
    );
}

/// Installs never create symlinks, but a package directory changed by hand
/// could; a path through one must not reach outside the package.
#[test]
fn an_asset_path_through_a_symlink_does_not_leave_the_package() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = installed_host(dir.path(), &["tasks"], PluginSettings::default(), None);
    let status = plugins.status_of("tasks").unwrap();
    let key = status_key(&plugins);
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink(&outside, plugins.package_dir("tasks").join("dist").join("link")).unwrap();

    assert!(plugins.asset(&key, "tasks", &status.build, "dist/link/secret.txt").is_none());
    assert!(plugins.asset(&key, "tasks", &status.build, "dist/link").is_none());
}

/// The key is made by whichever caller asks first; two of them must not
/// each make one. `INSERT OR IGNORE` + read-back is what makes them agree.
#[test]
fn two_first_asks_for_the_capability_key_agree() {
    let dir = tempfile::tempdir().unwrap();
    // Forced on, so no switch has to be written (and no status read has
    // made the key already) before the race.
    let config = PluginSettings {
        enable: Some("tasks".into()),
        disable: None,
    };
    let plugins = Arc::new(host(dir.path(), config, None));
    // Place the package without `Plugins::install`, which would make the
    // key itself.
    crate::install::install(plugins.instance_dir(), &package_bytes("tasks", "0.1.0")).unwrap();

    let (first, second) = (plugins.clone(), plugins.clone());
    let first = std::thread::spawn(move || first.status_of("tasks").unwrap().entry.unwrap());
    let second = std::thread::spawn(move || second.status_of("tasks").unwrap().entry.unwrap());
    assert_eq!(first.join().unwrap(), second.join().unwrap());
}

#[test]
fn the_content_types_are_the_contract_s_own() {
    for (path, kind) in [
        ("a.js", "text/javascript"),
        ("a.mjs", "text/javascript"),
        ("a.css", "text/css"),
        ("a.json", "application/json"),
        ("a.svg", "image/svg+xml"),
        ("a.png", "image/png"),
        ("a.woff2", "font/woff2"),
        ("a.WOFF2", "font/woff2"),
        ("a.wasm", "application/wasm"),
        ("a.txt", "application/octet-stream"),
        ("a.tar.gz", "application/octet-stream"),
        ("no-extension", "application/octet-stream"),
    ] {
        assert_eq!(content_type(path), kind, "{path}");
    }
}

#[test]
fn the_switch_is_config_then_decision_then_off() {
    let manifest: Manifest = serde_json::from_value(json!({
        "id": "notes",
        "version": "0.1.0",
        "name": "notes",
        "engines": {"droppen": "^0.1.0"},
        "permissions": ["storage"],
        "aliases": ["/notes"],
    }))
    .unwrap();
    let decided = |enabled| Decision {
        enabled,
        by: Some("ada".into()),
        at: "2026-10-17T00:00:00.000Z".into(),
        reason: DecisionReason::Settings,
    };
    let build = "0.1.0-0123456789ab";
    assert!(
        !manifest.effective(false, false, None, build).enabled,
        "off until something says otherwise"
    );
    assert!(manifest.effective(false, false, Some(&decided(true)), build).enabled);
    assert!(!manifest.effective(false, false, Some(&decided(false)), build).enabled);
    let pinned = manifest.effective(true, false, Some(&decided(false)), build);
    assert!(pinned.enabled && pinned.forced, "the configuration beats the instance");
    assert!(pinned.entry.is_none(), "a switch cannot make the URL itself");
    let both = manifest.effective(true, true, Some(&decided(true)), build);
    assert!(!both.enabled && both.forced, "disable beats enable");
    assert!(both.reason.is_some());
    assert_eq!(
        manifest.effective(false, false, Some(&decided(true)), build).reason,
        None,
        "nothing to explain"
    );

    let mut future = manifest.clone();
    future.engines.droppen = "^0.2.0".parse().unwrap();
    let status = future.effective(true, false, None, build);
    assert!(!status.enabled && !status.compatible, "never on when the host cannot run it");
    assert!(status.switched_on, "but still wanted, so the page can say it needs an update");
    assert!(status.reason.unwrap().contains("^0.2.0"));
    assert!(future.effective(false, false, Some(&decided(true)), build).switched_on);
    assert!(
        !future.effective(false, false, Some(&decided(false)), build).switched_on,
        "switched off: nothing to say"
    );
    assert!(!future.effective(true, true, None, build).switched_on, "pinned off");
}

#[test]
fn a_store_moved_away_is_reopened_fresh_and_a_reset_one_is_noticed() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = installed_host(dir.path(), &["notes"], PluginSettings::default(), None);
    let put = |expected| PutDoc {
        expected_revision: expected,
        value: json!(1),
    };
    plugins.put("notes", "a", put(None), None).unwrap();
    let aside = plugins.instance_dir().join("plugins").join("notes.purged-1");
    std::fs::rename(plugins.dir("notes"), &aside).unwrap();
    assert!(matches!(plugins.get("notes", "a"), Err(PluginError::Store(StoreError::DocNotFound(_)))));
    plugins.put("notes", "a", put(None), None).expect("a fresh store, not the moved file");
    assert!(plugins.store_path("notes").exists());
    assert_eq!(plugins.status_of("notes").unwrap().notice, None);

    std::fs::write(plugins.dir("notes").join("store.corrupt-17"), b"").unwrap();
    std::fs::write(plugins.dir("notes").join("store.corrupt-17-wal"), b"").unwrap();
    let notice = plugins.status_of("notes").unwrap().notice.expect("a notice");
    assert!(notice.contains("store.corrupt-17") && !notice.contains("-wal"), "{notice}");
}

#[test]
fn entry_urls_encode_what_a_path_segment_may_not_carry() {
    assert_eq!(
        entry_url("k", "tasks", "1.0.0-abcdef012345", "dist/index.js"),
        "/plugins/k/tasks/1.0.0-abcdef012345/dist/index.js"
    );
    assert_eq!(entry_url("k", "tasks", "b", "dist/a b#c.js"), "/plugins/k/tasks/b/dist/a%20b%23c.js");
}
