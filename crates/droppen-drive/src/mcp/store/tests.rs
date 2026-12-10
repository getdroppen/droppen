use super::*;

fn store_at(dir: &std::path::Path, instance: &str) -> McpServerStore {
    let paths = Paths::for_instance(dir.to_path_buf(), instance);
    McpServerStore::of(&paths)
}

fn http_create(url: &str, headers: Vec<(&str, &str)>) -> McpServerUpdate {
    McpServerUpdate {
        transport: Some(McpTransport::Http).into(),
        url: Some(url.to_string()).into(),
        headers: Some(
            headers
                .into_iter()
                .map(|(name, value)| McpHeaderInput {
                    name: name.to_string(),
                    value: value.to_string(),
                })
                .collect(),
        )
        .into(),
        ..Default::default()
    }
}

fn stdio_create(command: &str, args: &[&str], env: Option<&str>) -> McpServerUpdate {
    McpServerUpdate {
        transport: Some(McpTransport::Stdio).into(),
        command: Some(command.to_string()).into(),
        args: Some(args.iter().map(|a| (*a).to_string()).collect()).into(),
        env: env.map(str::to_string).into(),
        ..Default::default()
    }
}

#[test]
fn http_and_stdio_servers_round_trip_without_echoing_secrets() {
    let home = tempfile::tempdir().expect("tempdir");
    let store = store_at(home.path(), "default");

    let (http, created) = store
        .upsert(
            "example-memory",
            &McpServerUpdate {
                name: Some("Example Memory".into()).into(),
                agents: Some(vec!["agy".into(), "agy".into(), "opencode".into()]).into(),
                timeout_secs: Some(Some(45)),
                ..http_create(
                    "https://mcp.example.test/v1/mcp",
                    vec![("Authorization", "Bearer example-mcp-aaaaaaaa"), ("X-Api-Key", "example-key-bbbbbbbb")],
                )
            },
        )
        .expect("create http");
    assert!(created);
    assert_eq!(http.name, "Example Memory");
    assert!(http.enabled);
    assert_eq!(http.agents, vec!["agy", "opencode"]);
    assert_eq!(http.timeout_secs, Some(45));

    let http_json = serde_json::to_string(&http.info()).expect("encode");
    assert!(http_json.contains("Authorization"), "{http_json}");
    assert!(http_json.contains("X-Api-Key"), "{http_json}");
    assert!(!http_json.contains("example-mcp-aaaaaaaa"), "secret leaked: {http_json}");
    assert!(!http_json.contains("example-key-bbbbbbbb"), "secret leaked: {http_json}");
    let dbg = format!("{http:?}");
    assert!(!dbg.contains("example-mcp-aaaaaaaa"), "Debug leaked secret: {dbg}");

    let (stdio, created) = store
        .upsert(
            "example-local",
            &stdio_create(
                "/usr/local/bin/example-mcp",
                &["--stdio"],
                Some("MCP_API_KEY=example-env-cccccccc\nexport MODE=readonly"),
            ),
        )
        .expect("create stdio");
    assert!(created);
    assert_eq!(stdio.name, "example-local");
    let stdio_json = serde_json::to_string(&stdio.info()).expect("encode");
    assert!(stdio_json.contains("MCP_API_KEY"), "{stdio_json}");
    assert!(stdio_json.contains("MODE"), "{stdio_json}");
    assert!(!stdio_json.contains("example-env-cccccccc"), "secret leaked: {stdio_json}");
    assert!(!format!("{stdio:?}").contains("example-env-cccccccc"));

    // Exact-value redaction covers both full headers, bare bearer tokens,
    // and stdio env values.
    let sample = "failed Bearer example-mcp-aaaaaaaa / bare example-mcp-aaaaaaaa / env example-env-cccccccc";
    let (secrets, all_parsed) = store.try_all_secrets().expect("secrets");
    assert!(all_parsed);
    let redacted = droppen_base::process_env::redact_values_and_secrets(sample, secrets.iter().map(String::as_str));
    assert!(!redacted.contains("example-mcp-aaaaaaaa"), "{redacted}");
    assert!(!redacted.contains("example-env-cccccccc"), "{redacted}");
    assert_eq!(redacted, "failed [redacted] / bare [redacted] / env [redacted]");
}

#[test]
fn patch_semantics_preserve_omitted_fields_and_clear_explicit_empty_fields() {
    let home = tempfile::tempdir().expect("tempdir");
    let store = store_at(home.path(), "default");

    store
        .upsert(
            "example-http",
            &McpServerUpdate {
                timeout_secs: Some(Some(60)),
                ..http_create("https://mcp.example.test/mcp", vec![("Authorization", "Bearer keep-aaaaaaaa")])
            },
        )
        .expect("create");

    let before = store.get("example-http").expect("stored");
    let check = McpServerCheck::ended(McpServerCheckState::Failed, Some("redacted diag".into()));
    assert!(store.record_check(&before, &check));

    // Patching only enabled/name keeps headers, url, timeout, and lastCheck.
    let (patched, created) = store
        .upsert(
            "example-http",
            &McpServerUpdate {
                name: Some("Renamed".into()).into(),
                enabled: Some(false).into(),
                ..Default::default()
            },
        )
        .expect("patch");
    assert!(!created);
    assert_eq!(patched.name, "Renamed");
    assert!(!patched.enabled);
    assert_eq!(patched.headers.len(), 1);
    assert_eq!(patched.headers[0].value, "Bearer keep-aaaaaaaa");
    assert_eq!(patched.timeout_secs, Some(60));
    assert!(patched.last_check.is_some(), "metadata-only patch keeps lastCheck");
    assert!(patched.info().last_check.0.expect("lastCheck").error.0.is_none(), "DTO strips error");

    // Clearing headers and timeout resets them and invalidates lastCheck.
    let (cleared, _) = store
        .upsert(
            "example-http",
            &McpServerUpdate {
                headers: Some(vec![]).into(),
                timeout_secs: Some(None),
                ..Default::default()
            },
        )
        .expect("clear");
    assert!(cleared.headers.is_empty());
    assert_eq!(cleared.timeout_secs, None);
    assert!(cleared.last_check.is_none(), "runtime config change clears lastCheck");

    // Switching transport from http to stdio purges old http fields.
    let (switched, _) = store
        .upsert(
            "example-http",
            &stdio_create("example-bin", &["serve"], Some("TOKEN=example-env-dddddddd")),
        )
        .expect("switch");
    assert_eq!(switched.transport, McpTransport::Stdio);
    assert!(switched.url.is_empty());
    assert!(switched.headers.is_empty());
    assert_eq!(switched.env.len(), 1);

    // Clearing env with empty string clears all env vars.
    let (env_cleared, _) = store
        .upsert(
            "example-http",
            &McpServerUpdate {
                env: Some("  \n# empty\n".into()).into(),
                ..Default::default()
            },
        )
        .expect("clear env");
    assert!(env_cleared.env.is_empty());
}

#[test]
fn a_server_created_again_under_its_id_gets_a_new_generation() {
    let home = tempfile::tempdir().expect("tempdir");
    let store = store_at(home.path(), "default");
    let (first, _) = store
        .upsert("example-memory", &http_create("https://mcp.example.test/mcp", vec![]))
        .expect("create");
    assert!(!first.generation.is_empty());
    let (patched, _) = store
        .upsert(
            "example-memory",
            &McpServerUpdate {
                enabled: Some(false).into(),
                ..Default::default()
            },
        )
        .expect("patch");
    assert_eq!(patched.generation, first.generation, "an update keeps the generation");
    store.remove("example-memory").expect("remove");
    let (again, created) = store
        .upsert("example-memory", &http_create("https://mcp.example.test/mcp", vec![]))
        .expect("recreate");
    assert!(created);
    assert_ne!(again.generation, first.generation, "a new row, a new generation");
    assert!(
        !serde_json::to_string(&again.info()).expect("encode").contains(&again.generation),
        "not part of the API"
    );
}

#[test]
fn instances_stay_completely_isolated() {
    let home = tempfile::tempdir().expect("tempdir");
    let default_store = store_at(home.path(), "default");
    let staging_store = store_at(home.path(), "staging");

    default_store
        .upsert("example-a", &http_create("https://a.example.test/mcp", vec![]))
        .expect("default");
    staging_store
        .upsert("example-b", &http_create("https://b.example.test/mcp", vec![]))
        .expect("staging");

    assert_eq!(
        default_store.list().into_iter().map(|s| s.id).collect::<Vec<_>>(),
        vec!["example-a".to_string()]
    );
    assert_eq!(
        staging_store.list().into_iter().map(|s| s.id).collect::<Vec<_>>(),
        vec!["example-b".to_string()]
    );
    assert!(default_store.get("example-b").is_none());
    assert!(staging_store.get("example-a").is_none());
}

#[test]
fn invalid_inputs_and_reserved_names_are_rejected_without_quoting_secrets() {
    let home = tempfile::tempdir().expect("tempdir");
    let store = store_at(home.path(), "default");

    // Reserved id and invalid slugs.
    assert!(store.upsert(RESERVED_SERVER_ID, &http_create("https://a.example.test", vec![])).is_err());
    assert!(store.upsert("../escape", &http_create("https://a.example.test", vec![])).is_err());
    assert!(store.upsert("Upper", &http_create("https://a.example.test", vec![])).is_err());
    assert!(store.upsert("-leading", &http_create("https://a.example.test", vec![])).is_err());

    // URL rules: bad scheme, embedded userinfo, control chars.
    assert!(store.upsert("u1", &http_create("file:///etc/passwd", vec![])).is_err());
    assert!(store
        .upsert("u2", &http_create("https://user:pass@mcp.example.test/mcp", vec![]))
        .is_err());
    assert!(store.upsert("u3", &http_create("https://mcp.example.test/a\nb", vec![])).is_err());

    // Header rules: CRLF, controlled header, duplicate case-insensitively.
    let secret = "example-hdr-eeeeeeee";
    let crlf_err = store
        .upsert(
            "h1",
            &http_create("https://mcp.example.test/mcp", vec![("X-Custom", &format!("{secret}\r\nX-Evil: 1"))]),
        )
        .expect_err("crlf rejected")
        .to_string();
    assert!(!crlf_err.contains(secret), "error must not quote secret value: {crlf_err}");
    assert!(store
        .upsert("h2", &http_create("https://mcp.example.test/mcp", vec![("Host", "evil.test")]))
        .is_err());
    assert!(store
        .upsert("h3", &http_create("https://mcp.example.test/mcp", vec![("Content-Type", "text/plain")]))
        .is_err());
    assert!(store
        .upsert(
            "h4",
            &http_create("https://mcp.example.test/mcp", vec![("X-Key", "one"), ("x-key", "two")])
        )
        .is_err());

    // Stdio rules: relative path, denied env keys, Droppen internal env keys.
    assert!(store.upsert("s1", &stdio_create("./relative-bin", &[], None)).is_err());
    assert!(store.upsert("s2", &stdio_create("example-bin", &[], Some("PATH=/tmp"))).is_err());
    assert!(store
        .upsert("s3", &stdio_create("example-bin", &[], Some("LD_PRELOAD=/tmp/x.so")))
        .is_err());
    assert!(store
        .upsert("s4", &stdio_create("example-bin", &[], Some("DROPPEN_AGENTS_TOKEN=rha1.x")))
        .is_err());

    // Cross-transport field mismatch.
    let mixed = McpServerUpdate {
        transport: Some(McpTransport::Http).into(),
        url: Some("https://mcp.example.test/mcp".into()).into(),
        command: Some("/bin/echo".into()).into(),
        ..Default::default()
    };
    assert!(store.upsert("m1", &mixed).is_err());

    // Timeout bounds.
    assert!(store
        .upsert(
            "t1",
            &McpServerUpdate {
                timeout_secs: Some(Some(0)),
                ..http_create("https://mcp.example.test/mcp", vec![])
            }
        )
        .is_err());
    assert!(store
        .upsert(
            "t2",
            &McpServerUpdate {
                timeout_secs: Some(Some(301)),
                ..http_create("https://mcp.example.test/mcp", vec![])
            }
        )
        .is_err());

    assert!(store.list().is_empty(), "rejected writes persist nothing");
}

/// N3: the URL a client was shown, saved back as is, keeps the saved query
/// credentials; a mask with nothing saved behind it is refused.
#[test]
fn a_masked_query_value_saved_back_keeps_the_saved_value() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store_at(dir.path(), "default");
    let original = "https://mcp.example.test/mcp?api_key=example-q-11111111&v=2&api_key=example-q-22222222&example-bare-33333333";
    store.upsert("example-http", &http_create(original, vec![])).expect("create");
    let shown = store.get("example-http").expect("server").info().url.0.expect("url");
    assert_eq!(
        shown,
        "https://mcp.example.test/mcp?api_key=[redacted]&v=[redacted]&api_key=[redacted]&[redacted]"
    );

    let update = |url: &str| McpServerUpdate {
        url: Some(url.to_string()).into(),
        ..Default::default()
    };
    store.upsert("example-http", &update(&shown)).expect("save the shown URL");
    assert_eq!(
        store.get("example-http").expect("server").url,
        original,
        "every saved value kept, in order"
    );

    // Encoded masks count too, and a value typed in replaces its mask.
    store
        .upsert(
            "example-http",
            &update("https://mcp.example.test/mcp?api_key=%5Bredacted%5D&v=3&api_key=example-q-44444444&%5bredacted%5d#top"),
        )
        .expect("partial edit");
    assert_eq!(
        store.get("example-http").expect("server").url,
        "https://mcp.example.test/mcp?api_key=example-q-11111111&v=3&api_key=example-q-44444444&example-bare-33333333#top"
    );

    // r3 L1: the first of two typed in, the second still masked: the second
    // keeps the second saved value, for a name and for bare tokens.
    store
        .upsert(
            "example-dup",
            &http_create(
                "https://mcp.example.test/mcp?k=example-k-aaaaaaaa&k=example-k-bbbbbbbb&example-bare-cccccccc&example-bare-dddddddd",
                vec![],
            ),
        )
        .expect("create dup");
    store
        .upsert(
            "example-dup",
            &update("https://mcp.example.test/mcp?k=example-k-xxxxxxxx&k=[redacted]&example-bare-yyyyyyyy&[redacted]"),
        )
        .expect("first typed in");
    assert_eq!(
        store.get("example-dup").expect("server").url,
        "https://mcp.example.test/mcp?k=example-k-xxxxxxxx&k=example-k-bbbbbbbb&example-bare-yyyyyyyy&example-bare-dddddddd"
    );

    // A mask for a parameter, occurrence or bare token that has no saved
    // value is a 400 and saves nothing.
    for url in [
        "https://mcp.example.test/mcp?token=[redacted]",
        "https://mcp.example.test/mcp?api_key=[redacted]&api_key=[redacted]&api_key=[redacted]",
        "https://mcp.example.test/mcp?[redacted]&[redacted]",
    ] {
        let error = store.upsert("example-http", &update(url)).expect_err(url);
        assert!(
            matches!(&error, StoreError::Invalid(message) if message.contains("[redacted]")),
            "{url}: {error:?}"
        );
    }
    assert_eq!(
        store.get("example-http").expect("server").url.matches("example-q-").count(),
        2,
        "unchanged"
    );

    // A new server has nothing saved for a mask to stand for.
    let error = store
        .upsert("example-new", &http_create("https://mcp.example.test/mcp?api_key=[redacted]", vec![]))
        .expect_err("no saved value");
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    assert!(store.get("example-new").is_none());
}

#[test]
fn sanitize_url_masks_query_values_and_extracts_both_raw_and_decoded_secrets() {
    let url = "https://mcp.example.test:8443/v1/mcp?api_key=example%2Fqry%2Fffffffff&v=2#frag";
    assert_eq!(sanitize_url_for_log(url), "https://mcp.example.test:8443/v1/mcp");
    assert_eq!(
        mask_url_query(url),
        "https://mcp.example.test:8443/v1/mcp?api_key=[redacted]&v=[redacted]"
    );
    assert_eq!(
        mask_url_query("https://mcp.example.test/mcp?baresecrettoken"),
        "https://mcp.example.test/mcp?[redacted]"
    );
    assert_eq!(mask_url_query("https://mcp.example.test/mcp"), "https://mcp.example.test/mcp");
    let secrets = url_query_secrets(url);
    assert!(secrets.contains(&"example%2Fqry%2Fffffffff".to_string()), "{secrets:?}");
    assert!(secrets.contains(&"example/qry/ffffffff".to_string()), "{secrets:?}");
}

#[test]
fn debug_formats_of_update_and_stored_never_leak_credentials() {
    let update = McpServerUpdate {
        transport: Some(McpTransport::Stdio).into(),
        url: Some("https://mcp.example.test/mcp?api_key=example-q-aaaaaaaa".into()).into(),
        headers: Some(vec![McpHeaderInput {
            name: "Authorization".into(),
            value: "Bearer example-h-bbbbbbbb".into(),
        }])
        .into(),
        env: Some("API_KEY=example-e-cccccccc".into()).into(),
        ..Default::default()
    };
    let dbg_update = format!("{update:?}");
    for leak in ["example-q-aaaaaaaa", "example-h-bbbbbbbb", "example-e-cccccccc"] {
        assert!(!dbg_update.contains(leak), "McpServerUpdate Debug leaked {leak}: {dbg_update}");
    }

    let stored = Stored {
        name: "n".into(),
        enabled: true,
        transport: McpTransport::Stdio,
        agents: vec![],
        url: "https://mcp.example.test/mcp?api_key=example-q-aaaaaaaa".into(),
        headers: vec![HttpHeader {
            name: "Authorization".into(),
            value: "Bearer example-h-bbbbbbbb".into(),
        }],
        command: "example-bin".into(),
        args: vec!["--flag".into()],
        env: vec![EnvVar {
            key: "API_KEY".into(),
            value: "example-e-cccccccc".into(),
        }],
        timeout_secs: None,
        last_check: None,
        generation: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    };
    let dbg_stored = format!("{stored:?}");
    for leak in ["example-q-aaaaaaaa", "example-h-bbbbbbbb", "example-e-cccccccc"] {
        assert!(!dbg_stored.contains(leak), "Stored Debug leaked {leak}: {dbg_stored}");
    }
}

#[test]
fn explicit_null_on_credential_patch_fields_is_rejected_and_use_projection_hides_args() {
    for bad in [r#"{"headers":null}"#, r#"{"env":null}"#, r#"{"url":null}"#] {
        let err = serde_json::from_str::<McpServerUpdate>(bad).expect_err(bad);
        assert!(err.to_string().contains("must not be null"), "{bad}: {err}");
    }
    // Omitted credential fields still deserialize cleanly (patch semantics).
    let ok: McpServerUpdate = serde_json::from_str(r#"{"enabled":false}"#).expect("omitted ok");
    assert!(ok.headers.is_none() && ok.env.is_none() && ok.url.is_none());

    let dir = tempfile::tempdir().expect("tempdir");
    let store = store_at(dir.path(), "default");
    let (saved, _) = store
        .upsert("s1", &stdio_create("example-bin", &["--secret-flag", "val"], None))
        .expect("create stdio");
    let primary = saved.info();
    assert_eq!(primary.args.0.as_deref(), Some(&["--secret-flag".to_string(), "val".to_string()][..]));
    assert_eq!(primary.args_count.0, Some(2));
    let use_view = saved.info_for_use();
    assert_eq!(use_view.args.0, None, "Use-class devices must not receive raw args");
    assert_eq!(use_view.args_count.0, Some(2));
}

#[test]
fn max_32_servers_enforced_and_unparseable_row_returns_conflict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store_at(dir.path(), "default");
    for i in 0..MAX_SERVERS {
        store
            .upsert(&format!("srv-{i:02}"), &http_create("https://mcp.example.test/mcp", vec![]))
            .unwrap_or_else(|e| panic!("server {i} failed: {e}"));
    }
    let over = store
        .upsert("srv-32", &http_create("https://mcp.example.test/mcp", vec![]))
        .expect_err("33rd server must fail");
    assert!(matches!(over, StoreError::Invalid(_)), "{over:?}");

    // Inject a row written by a hypothetical future version (unknown transport).
    let db = droppen_instance::db::at(&store.0);
    db.put_mcp_server_row("future-srv", r#"{"transport":"future_proto","url":"https://mcp.example.test"}"#)
        .expect("put future row");
    let conflict = store
        .upsert("future-srv", &http_create("https://mcp.example.test/mcp", vec![]))
        .expect_err("must not overwrite unparseable row");
    assert!(matches!(conflict, StoreError::Conflict(_)), "{conflict:?}");
    assert!(
        db.get_mcp_server_row("future-srv").unwrap().contains("future_proto"),
        "future row must remain untouched"
    );
}

/// A row this binary cannot parse still has its credential-shaped values
/// redacted, rather than silently dropping out of the redaction set.
#[test]
fn unparseable_row_still_contributes_its_credentials_to_redaction() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store_at(dir.path(), "default");
    store
        .upsert(
            "example-ok",
            &http_create("https://mcp.example.test/mcp", vec![("X-Api-Key", "example-ok-aaaaaaaa")]),
        )
        .expect("parseable row");
    droppen_instance::db::at(&store.0)
        .put_mcp_server_row(
            "future-srv",
            r#"{"transport":"future_proto","url":"https://mcp.example.test/mcp?key=example%2Ffut%2Fbbbbbbbb",
                    "headers":[{"name":"Authorization","value":"Bearer example-fut-cccccccc"}],
                    "env":[{"key":"TOKEN","value":"example-fut-dddddddd"}],"extra":{"value":"not-a-credential"}}"#,
        )
        .expect("future row");

    let (secrets, all_parsed) = store.try_all_secrets().expect("secrets");
    assert!(!all_parsed);
    for expected in [
        "example-ok-aaaaaaaa",
        "example%2Ffut%2Fbbbbbbbb",
        "example/fut/bbbbbbbb",
        "Bearer example-fut-cccccccc",
        "example-fut-dddddddd",
    ] {
        assert!(secrets.iter().any(|s| s == expected), "{expected} missing from {} secrets", secrets.len());
    }
    assert!(!secrets.iter().any(|s| s == "not-a-credential"));
    assert_eq!(store.list().len(), 1, "the unparseable row is not listed");
}

/// Only the database layer (`droppen-instance/src/db/{migrations,mcp}.rs`)
/// touches the `mcp_servers` SQL table directly; everything above goes
/// through [`McpServerStore`].
#[test]
fn only_db_layer_queries_mcp_servers_table_directly() {
    fn walk(dir: &std::path::Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name != "target") {
                    walk(&path, found);
                }
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }
    let root = std::fs::canonicalize(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).expect("repository root");
    let mut files = Vec::new();
    walk(&root.join("crates"), &mut files);
    let sql_pattern = ["FROM mcp_servers", "INTO mcp_servers", "TABLE IF NOT EXISTS mcp_servers"];
    let offenders: Vec<String> = files
        .iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(&root).ok()?.display().to_string();
            let text = std::fs::read_to_string(path).ok()?;
            let hits = sql_pattern.iter().any(|p| text.contains(p));
            if !hits {
                return None;
            }
            let allowed = matches!(
                rel.as_str(),
                "crates/droppen-instance/src/db/migrations.rs"
                    | "crates/droppen-instance/src/db/migrations/tests.rs"
                    | "crates/droppen-instance/src/db/mcp.rs"
                    | "crates/droppen-drive/src/mcp/store/tests.rs"
            );
            (!allowed).then_some(rel)
        })
        .collect();
    assert!(offenders.is_empty(), "direct SQL on mcp_servers outside db layer: {offenders:?}");
}
