use super::*;
use gotcha::config::toml::Value;

/// Run the test body again in a child process whose working directory is an
/// empty temporary directory and whose configuration environment is exactly
/// `env`.
///
/// `load` reads `configurations/` from the working directory and the
/// process environment; both are process-wide, and the harness runs tests
/// on threads. A test that needs either therefore gives itself a process of
/// its own: returns `true` in the child, whose caller runs the body, and
/// `false` in the parent, whose caller returns after checking the child
/// passed. The parent's own environment is inherited except for the names
/// this module reads, which `env` sets from scratch.
fn in_isolated_process(name: &str, env: &[(&str, &str)]) -> bool {
    const MARKER: &str = "DROPPEN_HTTP_CONFIG_TEST_CHILD";
    if std::env::var_os(MARKER).is_some() {
        return true;
    }
    let test = name.rsplit("::").next().unwrap_or(name);
    let dir = std::env::temp_dir().join(format!("droppen-http-config-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the child's directory");
    let mut command = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    command.args(["--exact", name, "--nocapture"]).current_dir(&dir).env(MARKER, "1");
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if key.starts_with("APP_") || matches!(key.as_ref(), "HOST" | "PORT" | "GOTCHA_ACTIVE_PROFILE") {
            command.env_remove(key.as_ref());
        }
    }
    command.envs(env.iter().copied());
    let output = command.output().expect("the child runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "the child running {name} failed or did not run:\n{stdout}\n{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    false
}

/// The defaults as they reach gotcha's builder.
fn defaults_value() -> Value {
    Value::try_from(Defaults::default()).expect("the defaults hold only strings and integers")
}

/// Every layer at once: typed defaults, the base file, the profile file,
/// `HOST`/`PORT`, and `APP_*` — each overriding the one before it, with
/// `${VAR}` substituted last.
#[test]
fn the_sources_keep_their_precedence() {
    const NAME: &str = "config::tests::the_sources_keep_their_precedence";
    if !in_isolated_process(
        NAME,
        &[
            ("GOTCHA_ACTIVE_PROFILE", "staging"),
            ("DROPPEN_CONFIG_TEST_HOME", "/profile-from-variable"),
            ("HOST", "10.0.0.3"),
            ("PORT", "9001"),
            ("APP_SERVER__PORT", "9002"),
        ],
    ) {
        return;
    }
    std::fs::create_dir_all("configurations").expect("the configuration directory");
    std::fs::write(
        "configurations/application.toml",
        "home_dir = \"/base\"\n\n[server]\nhost = \"10.0.0.1\"\nport = 1234\n\n[plugins]\nenable = \"from-file\"\n",
    )
    .expect("the base file");
    std::fs::write(
        "configurations/application_staging.toml",
        "home_dir = \"${DROPPEN_CONFIG_TEST_HOME}\"\n\n[server]\nhost = \"10.0.0.2\"\nport = 2345\n\n[plugins]\ndisable = \"from-profile\"\n",
    )
    .expect("the profile file");

    let config = load(Some("staging".into())).expect("the configuration loads");

    assert_eq!(
        config.home(),
        std::path::PathBuf::from("/profile-from-variable"),
        "the profile file wins over the base file, and ${{VAR}} is substituted"
    );
    assert_eq!(
        config.plugins.enabled().into_iter().collect::<Vec<_>>(),
        ["from-file"],
        "a key the profile does not name keeps the base file's value"
    );
    assert_eq!(config.plugins.disabled().into_iter().collect::<Vec<_>>(), ["from-profile"]);
    assert_eq!(config.server.host, "10.0.0.3", "HOST wins over both files when APP_SERVER__HOST is unset");
    assert_eq!(config.server.port, 9002, "APP_SERVER__PORT is the top layer");
    assert_eq!(
        config.auth.session_ttl_days(),
        DEFAULT_SESSION_TTL_DAYS,
        "the typed defaults sit underneath"
    );
}

/// With no configuration file at all, an environment value still reaches a
/// typed field: the defaults give mofa an integer to coerce against.
#[test]
fn app_server_port_loads_with_no_configuration_file() {
    const NAME: &str = "config::tests::app_server_port_loads_with_no_configuration_file";
    if !in_isolated_process(NAME, &[("APP_SERVER__PORT", "9000")]) {
        return;
    }
    let config = load(None).expect("environment-only configuration loads");
    assert_eq!(config.server.port, 9000, "the typed default lets the environment value coerce");
    assert_eq!(config.server.host, DEFAULT_HOST, "unset fields keep their defaults");
}

#[test]
fn port_and_host_fill_in_when_the_framework_names_are_unset() {
    const NAME: &str = "config::tests::port_and_host_fill_in_when_the_framework_names_are_unset";
    if !in_isolated_process(NAME, &[("HOST", "0.0.0.0"), ("PORT", "9000")]) {
        return;
    }
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.server.port, 9000);
    assert_eq!(config.server.host, "0.0.0.0");
}

#[test]
fn the_framework_names_win_over_port_and_host() {
    const NAME: &str = "config::tests::the_framework_names_win_over_port_and_host";
    if !in_isolated_process(NAME, &[("HOST", "0.0.0.0"), ("PORT", "9000"), ("APP_SERVER__PORT", "8701")]) {
        return;
    }
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.server.port, 8701, "APP_SERVER__PORT is the documented name");
    assert_eq!(config.server.host, "0.0.0.0", "and it only overrides what it names");
}

#[test]
fn an_unset_port_and_host_leave_the_defaults_alone() {
    const NAME: &str = "config::tests::an_unset_port_and_host_leave_the_defaults_alone";
    if !in_isolated_process(NAME, &[]) {
        return;
    }
    let config = load(None).expect("the configuration loads");
    assert_eq!((config.server.host.as_str(), config.server.port), (DEFAULT_HOST, DEFAULT_PORT));
}

/// A `PORT` that is not a port refuses to start when it is the value that
/// remains: mofa cannot coerce it against the default integer.
#[test]
fn an_unparsable_port_is_an_error_when_nothing_overrides_it() {
    const NAME: &str = "config::tests::an_unparsable_port_is_an_error_when_nothing_overrides_it";
    if !in_isolated_process(NAME, &[("PORT", "not-a-port")]) {
        return;
    }
    assert!(load(None).is_err());
}

/// `PORT` is merged as an `i64` and only checked against `u16` after every
/// source has spoken, so a value outside the port range is harmless when
/// `APP_SERVER__PORT` overrides it — as it was when the layer was a source.
#[test]
fn an_out_of_range_port_yields_to_the_framework_name() {
    const NAME: &str = "config::tests::an_out_of_range_port_yields_to_the_framework_name";
    for port in ["65536", "-1", "70000"] {
        if !in_isolated_process(NAME, &[("PORT", port), ("APP_SERVER__PORT", "3000")]) {
            continue;
        }
        let config = load(None).expect("the value that wins is a valid port");
        assert_eq!(config.server.port, 3000, "PORT={port} is overridden before it is range-checked");
        return;
    }
}

/// mofa maps every `APP_`-prefixed spelling to the same path — it lowercases
/// what follows the prefix and drops empty `__` segments — so the merge
/// order, not a literal name, is what makes the framework's names win.
#[test]
fn the_environment_source_wins_whatever_its_spelling() {
    const NAME: &str = "config::tests::the_environment_source_wins_whatever_its_spelling";
    if !in_isolated_process(NAME, &[]) {
        return;
    }
    std::env::set_var("PORT", "9000");
    std::env::set_var("HOST", "10.0.0.1");
    std::env::set_var("APP_server__port", "9001");
    std::env::set_var("APP_SERVER__host", "10.9.9.9");
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.server.port, 9001, "APP_server__port is APP_SERVER__PORT");
    assert_eq!(config.server.host, "10.9.9.9", "APP_SERVER__host is APP_SERVER__HOST");
    std::env::remove_var("APP_server__port");
    std::env::remove_var("APP_SERVER__host");

    std::env::set_var("APP_SERVER____PORT", "9001");
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.server.port, 9001, "mofa drops the empty segment");
}

/// Path placeholders resolve over the merged document, so a file that
/// names `${server.host}` sees the `HOST` layer too.
#[test]
fn a_path_placeholder_sees_the_port_and_host_layer() {
    const NAME: &str = "config::tests::a_path_placeholder_sees_the_port_and_host_layer";
    if !in_isolated_process(NAME, &[("HOST", "10.1.1.1")]) {
        return;
    }
    std::fs::create_dir_all("configurations").expect("the configuration directory");
    std::fs::write("configurations/application.toml", "home_dir = \"${server.host}\"\n").expect("the configuration file");
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.home(), std::path::PathBuf::from("10.1.1.1"));
}

/// `HOST`/`PORT` are strings in the merged document until the variable
/// processors run, so `${VAR}` is substituted in them like everywhere else;
/// an unresolved placeholder becomes the empty string.
#[test]
fn host_and_port_are_variable_substituted() {
    const NAME: &str = "config::tests::host_and_port_are_variable_substituted";
    if !in_isolated_process(NAME, &[("HOST", "${DROPPEN_X}"), ("DROPPEN_X", "10.2.2.2")]) {
        return;
    }
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.server.host, "10.2.2.2");

    std::env::set_var("HOST", "${DROPPEN_MISSING}");
    let config = load(None).expect("an unresolved placeholder is not an error");
    assert_eq!(config.server.host, "", "an unresolved placeholder substitutes to nothing");
}

#[test]
fn the_instance_name_defaults_and_treats_blank_as_unset() {
    assert_eq!(AppConfig::default().instance(), droppen_instance::instance::DEFAULT_INSTANCE);
    let blank = AppConfig {
        instance: Some("   ".into()),
        ..AppConfig::default()
    };
    assert_eq!(blank.instance(), droppen_instance::instance::DEFAULT_INSTANCE);
    let set = AppConfig {
        instance: Some(" staging ".into()),
        ..AppConfig::default()
    };
    assert_eq!(set.instance(), "staging", "the name is trimmed, like every other config string");
}

#[test]
fn the_defaults_are_typed_so_a_string_port_can_coerce() {
    let value = defaults_value();
    let port = value.get("server").and_then(|s| s.get("port")).expect("server.port");
    assert!(port.is_integer(), "a string default would make APP_SERVER__PORT fail to deserialize");
    assert_eq!(port.as_integer(), Some(i64::from(DEFAULT_PORT)));
}

/// Same rule, one section over: without an integer to coerce against,
/// `APP_AUTH__SESSION_TTL_DAYS=14` would fail the whole configuration load.
#[test]
fn the_numeric_auth_settings_have_typed_defaults() {
    let value = defaults_value();
    let auth = value.get("auth").expect("auth section");
    for key in ["session_ttl_days", "lockout_attempts", "lockout_minutes"] {
        assert!(auth.get(key).is_some_and(Value::is_integer), "{key} must be typed");
    }
    assert!(auth.get("enabled").is_none(), "three-state, so there is nothing to default it to");
}

#[test]
fn the_auth_settings_default_when_nothing_is_configured() {
    const NAME: &str = "config::tests::the_auth_settings_default_when_nothing_is_configured";
    if !in_isolated_process(NAME, &[]) {
        return;
    }
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.auth.enabled(), None, "unset means 'on when accounts exist'");
    assert_eq!(config.auth.session_ttl_days(), DEFAULT_SESSION_TTL_DAYS);
    assert_eq!(config.auth.lockout_attempts(), DEFAULT_LOCKOUT_ATTEMPTS);
    assert_eq!(config.auth.lockout_minutes(), DEFAULT_LOCKOUT_MINUTES);
}

/// Everything an environment variable can say arrives as a string, so both
/// halves of the coercion story have to hold at once.
#[test]
fn the_auth_settings_survive_arriving_as_strings() {
    const NAME: &str = "config::tests::the_auth_settings_survive_arriving_as_strings";
    if !in_isolated_process(
        NAME,
        &[
            ("APP_AUTH__ENABLED", "true"),
            ("APP_AUTH__SESSION_TTL_DAYS", "14"),
            ("APP_AUTH__LOCKOUT_ATTEMPTS", "0"),
            ("APP_AUTH__LOCKOUT_MINUTES", "30"),
        ],
    ) {
        return;
    }
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.auth.enabled(), Some(true));
    assert_eq!(config.auth.session_ttl_days(), 14);
    assert_eq!(config.auth.lockout_attempts(), 0, "zero is honoured: it means never lock");
    assert_eq!(config.auth.lockout_minutes(), 30);
}

#[test]
fn a_real_boolean_in_the_config_file_works_too() {
    const NAME: &str = "config::tests::a_real_boolean_in_the_config_file_works_too";
    if !in_isolated_process(NAME, &[]) {
        return;
    }
    std::fs::create_dir_all("configurations").expect("the configuration directory");
    std::fs::write("configurations/application.toml", "[auth]\nenabled = false\n").expect("the configuration file");
    let config = load(None).expect("the configuration loads");
    assert_eq!(config.auth.enabled(), Some(false));
}

/// A nonsense value is a refusal at boot rather than a silent fallback: the
/// one thing worse than an unreadable `auth.enabled` is one that quietly
/// reads as "off".
#[test]
fn an_unparseable_enabled_is_an_error_not_a_default() {
    const NAME: &str = "config::tests::an_unparseable_enabled_is_an_error_not_a_default";
    if !in_isolated_process(NAME, &[]) {
        return;
    }
    std::fs::create_dir_all("configurations").expect("the configuration directory");
    std::fs::write("configurations/application.toml", "[auth]\nenabled = \"maybe\"\n").expect("the configuration file");
    assert!(load(None).is_err());
}

#[test]
fn plugin_switches_default_to_nothing_and_read_comma_separated_strings() {
    assert!(PluginSettings::default().enabled().is_empty());
    assert!(PluginSettings::default().disabled().is_empty());
    let value = defaults_value();
    let plugins = value.get("plugins").expect("plugins section");
    for key in ["enable", "disable"] {
        assert!(plugins.get(key).is_some_and(Value::is_str), "{key} is a typed string");
    }

    let settings = PluginSettings {
        enable: Some(" tasks, notes ,,".into()),
        disable: Some("notes".into()),
    };
    assert_eq!(settings.enabled().into_iter().collect::<Vec<_>>(), ["notes", "tasks"]);
    assert_eq!(settings.disabled().into_iter().collect::<Vec<_>>(), ["notes"]);
}

/// Zero days would mint tokens that have already expired; the accessor
/// treats it as unset rather than as "nobody may ever log in".
#[test]
fn a_zero_session_lifetime_falls_back_rather_than_expiring_every_token() {
    let settings = AuthSettings {
        session_ttl_days: Some(0),
        lockout_minutes: Some(0),
        ..AuthSettings::default()
    };
    assert_eq!(settings.session_ttl_days(), DEFAULT_SESSION_TTL_DAYS);
    assert_eq!(settings.lockout_minutes(), DEFAULT_LOCKOUT_MINUTES);
}

#[test]
fn agent_quotas_have_expected_defaults_and_support_zero_for_unlimited() {
    let default = AgentsSettings::default();
    assert_eq!(default.max_starts_per_hour(), Some(DEFAULT_AGENT_MAX_STARTS_PER_HOUR as usize));
    assert_eq!(default.max_active_spawned(), Some(DEFAULT_AGENT_MAX_ACTIVE_SPAWNED as usize));
    assert_eq!(default.max_answers_per_minute(), Some(DEFAULT_AGENT_MAX_ANSWERS_PER_MINUTE as usize));
    // Written out rather than read from the constant: changing it is a choice.
    assert_eq!(default.max_scheduled_starts_per_hour(), Some(60));
    assert_eq!(default.max_scheduled_messages_per_hour(), Some(120));
    assert_eq!(
        default.status_waiting_after(),
        Some(std::time::Duration::from_secs(
            u64::from(DEFAULT_AGENT_STATUS_WAITING_THRESHOLD_MINUTES) * 60
        ))
    );
    assert_eq!(
        default.status_turn_end_hold_cap(),
        std::time::Duration::from_secs(u64::from(DEFAULT_AGENT_STATUS_TURN_END_HOLD_MINUTES) * 60)
    );

    let unlimited = AgentsSettings {
        max_starts_per_hour: Some(0),
        max_active_spawned: Some(0),
        max_answers_per_minute: Some(0),
        max_scheduled_starts_per_hour: Some(0),
        max_scheduled_messages_per_hour: Some(0),
        schedules: None,
        approvals: None,
        status_waiting_minutes: Some(0),
        status_waiting_threshold_minutes: None,
        status_turn_end_hold_minutes: None,
        status_receipt_max_depth: Some(0),
    };
    assert_eq!(unlimited.max_starts_per_hour(), None);
    assert_eq!(unlimited.max_active_spawned(), None);
    assert_eq!(unlimited.max_answers_per_minute(), None);
    assert_eq!(unlimited.max_scheduled_starts_per_hour(), None);
    assert_eq!(unlimited.max_scheduled_messages_per_hour(), None);
    assert_eq!(unlimited.status_waiting_after(), None, "0 turns waiting receipts off");
    assert_eq!(
        unlimited.status_turn_end_hold_cap(),
        std::time::Duration::from_secs(u64::from(DEFAULT_AGENT_STATUS_TURN_END_HOLD_MINUTES) * 60),
        "legacy 0 leaves hold cap at its default"
    );
    assert_eq!(unlimited.status_receipt_max_depth(), None, "0 leaves only the rate limit");
    assert_eq!(default.status_receipt_max_depth(), Some(100));

    // Legacy key alone applies to both waiting threshold and turn_end hold cap.
    let legacy = AgentsSettings {
        max_starts_per_hour: Some(25),
        max_active_spawned: Some(40),
        max_answers_per_minute: Some(15),
        max_scheduled_starts_per_hour: Some(90),
        max_scheduled_messages_per_hour: Some(45),
        schedules: None,
        approvals: None,
        status_waiting_minutes: Some(2),
        status_waiting_threshold_minutes: None,
        status_turn_end_hold_minutes: None,
        status_receipt_max_depth: Some(7),
    };
    assert_eq!(legacy.max_starts_per_hour(), Some(25));
    assert_eq!(legacy.max_active_spawned(), Some(40));
    assert_eq!(legacy.max_answers_per_minute(), Some(15));
    assert_eq!(legacy.max_scheduled_starts_per_hour(), Some(90));
    assert_eq!(legacy.max_scheduled_messages_per_hour(), Some(45));
    assert_eq!(legacy.status_waiting_after(), Some(std::time::Duration::from_secs(120)));
    assert_eq!(legacy.status_turn_end_hold_cap(), std::time::Duration::from_secs(120));
    assert_eq!(legacy.status_receipt_max_depth(), Some(7));

    // Split keys work independently and override legacy key per-setting.
    let waiting_only = AgentsSettings {
        status_waiting_threshold_minutes: Some(2),
        ..AgentsSettings::default()
    };
    assert_eq!(waiting_only.status_waiting_after(), Some(std::time::Duration::from_secs(120)));
    assert_eq!(
        waiting_only.status_turn_end_hold_cap(),
        std::time::Duration::from_secs(u64::from(DEFAULT_AGENT_STATUS_TURN_END_HOLD_MINUTES) * 60)
    );

    let hold_only = AgentsSettings {
        status_turn_end_hold_minutes: Some(9),
        ..AgentsSettings::default()
    };
    assert_eq!(
        hold_only.status_waiting_after(),
        Some(std::time::Duration::from_secs(
            u64::from(DEFAULT_AGENT_STATUS_WAITING_THRESHOLD_MINUTES) * 60
        ))
    );
    assert_eq!(hold_only.status_turn_end_hold_cap(), std::time::Duration::from_secs(540));

    let overridden = AgentsSettings {
        status_waiting_minutes: Some(3),
        status_waiting_threshold_minutes: Some(2),
        status_turn_end_hold_minutes: Some(8),
        ..AgentsSettings::default()
    };
    assert_eq!(overridden.status_waiting_after(), Some(std::time::Duration::from_secs(120)));
    assert_eq!(overridden.status_turn_end_hold_cap(), std::time::Duration::from_secs(480));

    let zero_hold_overrides_legacy = AgentsSettings {
        status_waiting_minutes: Some(3),
        status_waiting_threshold_minutes: Some(0),
        status_turn_end_hold_minutes: Some(0),
        ..AgentsSettings::default()
    };
    assert_eq!(zero_hold_overrides_legacy.status_waiting_after(), None);
    assert_eq!(
        zero_hold_overrides_legacy.status_turn_end_hold_cap(),
        std::time::Duration::from_secs(u64::from(DEFAULT_AGENT_STATUS_TURN_END_HOLD_MINUTES) * 60),
        "explicit 0 on status_turn_end_hold_minutes falls back to default, not legacy"
    );

    let clamped = AgentsSettings {
        status_waiting_threshold_minutes: Some(MAX_AGENT_STATUS_MINUTES + 100),
        status_turn_end_hold_minutes: Some(MAX_AGENT_STATUS_MINUTES + 500),
        status_waiting_minutes: Some(MAX_AGENT_STATUS_MINUTES + 1),
        ..AgentsSettings::default()
    };
    let max_dur = std::time::Duration::from_secs(u64::from(MAX_AGENT_STATUS_MINUTES) * 60);
    assert_eq!(clamped.status_waiting_after(), Some(max_dur));
    assert_eq!(clamped.status_turn_end_hold_cap(), max_dur);
    // When both split keys are set, legacy status_waiting_minutes is overridden and not warned.
    assert_eq!(
        clamped.clamped_status_minutes(),
        vec![
            ("status_waiting_threshold_minutes", MAX_AGENT_STATUS_MINUTES + 100),
            ("status_turn_end_hold_minutes", MAX_AGENT_STATUS_MINUTES + 500),
        ]
    );
    // When both split keys are within range, an out-of-range overridden legacy key emits no warning.
    assert!(AgentsSettings {
        status_waiting_threshold_minutes: Some(2),
        status_turn_end_hold_minutes: Some(5),
        status_waiting_minutes: Some(MAX_AGENT_STATUS_MINUTES + 50),
        ..AgentsSettings::default()
    }
    .clamped_status_minutes()
    .is_empty());
    // When at least one split key is unset, an out-of-range legacy key is in effect and reported.
    assert_eq!(
        AgentsSettings {
            status_waiting_threshold_minutes: Some(2),
            status_turn_end_hold_minutes: None,
            status_waiting_minutes: Some(MAX_AGENT_STATUS_MINUTES + 50),
            ..AgentsSettings::default()
        }
        .clamped_status_minutes(),
        vec![("status_waiting_minutes", MAX_AGENT_STATUS_MINUTES + 50)]
    );
    assert_eq!(
        AgentsSettings {
            status_waiting_minutes: Some(MAX_AGENT_STATUS_MINUTES + 1),
            ..AgentsSettings::default()
        }
        .clamped_status_minutes(),
        vec![("status_waiting_minutes", MAX_AGENT_STATUS_MINUTES + 1)]
    );
    assert!(default.clamped_status_minutes().is_empty());
    assert!(AgentsSettings {
        status_waiting_threshold_minutes: Some(MAX_AGENT_STATUS_MINUTES),
        status_turn_end_hold_minutes: Some(MAX_AGENT_STATUS_MINUTES),
        ..AgentsSettings::default()
    }
    .clamped_status_minutes()
    .is_empty());

    let value = defaults_value();
    let agents = value.get("agents").expect("agents section");
    for key in [
        "max_starts_per_hour",
        "max_active_spawned",
        "max_answers_per_minute",
        "max_scheduled_starts_per_hour",
        "max_scheduled_messages_per_hour",
        "status_receipt_max_depth",
    ] {
        assert!(agents.get(key).is_some_and(Value::is_integer), "{key} is a typed integer");
    }
    for key in [
        "status_waiting_minutes",
        "status_waiting_threshold_minutes",
        "status_turn_end_hold_minutes",
    ] {
        assert!(
            agents.get(key).is_none(),
            "{key} must stay unset in defaults so legacy fallback can tell unset from default"
        );
    }
}

#[test]
fn split_status_settings_load_from_env_and_toml_with_legacy_fallback() {
    const NAME: &str = "config::tests::split_status_settings_load_from_env_and_toml_with_legacy_fallback";
    if !in_isolated_process(NAME, &[("APP_AGENTS__STATUS_WAITING_THRESHOLD_MINUTES", "2")]) {
        return;
    }
    // Env var alone (no config file): waiting = 2m, hold cap = default 5m.
    let config = load(None).expect("env-only split config loads");
    assert_eq!(config.agents.status_waiting_after(), Some(std::time::Duration::from_secs(120)));
    assert_eq!(config.agents.status_turn_end_hold_cap(), std::time::Duration::from_secs(300));

    // Legacy key in TOML sets hold cap while env overrides waiting threshold.
    std::fs::create_dir_all("configurations").expect("config dir");
    std::fs::write("configurations/application.toml", "[agents]\nstatus_waiting_minutes = 7\n").expect("toml");
    let config = load(None).expect("mixed legacy toml + new env loads");
    assert_eq!(config.agents.status_waiting_after(), Some(std::time::Duration::from_secs(120)));
    assert_eq!(config.agents.status_turn_end_hold_cap(), std::time::Duration::from_secs(420));

    // Unsetting the new env var lets the legacy TOML key drive both.
    std::env::remove_var("APP_AGENTS__STATUS_WAITING_THRESHOLD_MINUTES");
    let config = load(None).expect("legacy-only toml loads");
    assert_eq!(config.agents.status_waiting_after(), Some(std::time::Duration::from_secs(420)));
    assert_eq!(config.agents.status_turn_end_hold_cap(), std::time::Duration::from_secs(420));

    // Setting APP_AGENTS__STATUS_TURN_END_HOLD_MINUTES overrides only hold cap.
    std::env::set_var("APP_AGENTS__STATUS_TURN_END_HOLD_MINUTES", "11");
    let config = load(None).expect("hold cap env override loads");
    assert_eq!(config.agents.status_waiting_after(), Some(std::time::Duration::from_secs(420)));
    assert_eq!(config.agents.status_turn_end_hold_cap(), std::time::Duration::from_secs(660));

    // Invalid string refuses to load rather than silently defaulting.
    std::env::set_var("APP_AGENTS__STATUS_TURN_END_HOLD_MINUTES", "not-a-number");
    assert!(load(None).is_err());
}

/// What sessions may do with schedules is one of three words, whatever their
/// case; a word that is none of them allows nothing and can be told.
#[test]
fn an_unknown_word_for_the_schedules_switch_allows_nothing() {
    let says = |word: Option<&str>| {
        let settings = AgentsSettings {
            schedules: word.map(str::to_string),
            ..AgentsSettings::default()
        };
        (settings.schedules(), settings.unknown_schedules().map(str::to_string))
    };
    assert_eq!(says(None), (AgentSchedules::Manage, None));
    assert_eq!(says(Some("manage")), (AgentSchedules::Manage, None));
    assert_eq!(says(Some(" Read ")), (AgentSchedules::Read, None));
    assert_eq!(says(Some("off")), (AgentSchedules::Off, None));
    for word in ["", "none", "false", "readonly"] {
        assert_eq!(says(Some(word)), (AgentSchedules::Off, Some(word.to_string())), "{word:?}");
    }
}

/// Whether sessions may approve for a person is one of two words, or the
/// boolean for it, whatever the case; a word that is neither is `off` and can
/// be told.
#[test]
fn an_unknown_word_for_the_approvals_switch_turns_it_off() {
    let says = |word: Option<&str>| {
        let settings = AgentsSettings {
            approvals: word.map(str::to_string),
            ..AgentsSettings::default()
        };
        (settings.approvals(), settings.unknown_approvals().map(str::to_string))
    };
    assert_eq!(says(None), (AgentApprovals::On, None));
    assert_eq!(says(Some("on")), (AgentApprovals::On, None));
    assert_eq!(says(Some(" OFF ")), (AgentApprovals::Off, None));
    assert_eq!(says(Some("true")), (AgentApprovals::On, None));
    assert_eq!(says(Some("False")), (AgentApprovals::Off, None));
    for word in ["", "allow", "1", "0", "manage"] {
        assert_eq!(says(Some(word)), (AgentApprovals::Off, Some(word.to_string())), "{word:?}");
    }
}

/// The switch is read from the file in the working directory, which is the
/// home directory for every way Droppen is installed, and from the
/// environment, which wins.
#[test]
fn the_approvals_switch_loads_from_toml_and_env() {
    const NAME: &str = "config::tests::the_approvals_switch_loads_from_toml_and_env";
    if !in_isolated_process(NAME, &[]) {
        return;
    }
    let approvals = || load(None).expect("loads").agents.approvals();
    assert_eq!(approvals(), AgentApprovals::On, "nothing set");
    std::fs::create_dir_all("configurations").expect("config dir");
    std::fs::write("configurations/application.toml", "[agents]\n").expect("toml");
    assert_eq!(approvals(), AgentApprovals::On, "a table that does not say");
    std::fs::write("configurations/application.toml", "[agents]\napprovals = \"off\"\n").expect("toml");
    assert_eq!(approvals(), AgentApprovals::Off, "the file");
    std::env::set_var("APP_AGENTS__APPROVALS", "on");
    assert_eq!(approvals(), AgentApprovals::On, "the environment over the file");
    std::env::set_var("APP_AGENTS__APPROVALS", "nonsense");
    assert_eq!(approvals(), AgentApprovals::Off, "a word that is neither");
}

/// The booleans mean the words, in each place the switch is read from, and
/// whichever of the two another place uses.
#[test]
fn the_approvals_switch_is_a_word_or_a_boolean_in_every_source() {
    const NAME: &str = "config::tests::the_approvals_switch_is_a_word_or_a_boolean_in_every_source";
    if !in_isolated_process(NAME, &[]) {
        return;
    }
    let (on, off) = (AgentApprovals::On, AgentApprovals::Off);
    let written = [("\"on\"", on), ("true", on), ("\"off\"", off), ("false", off)];
    let file = |name: &str, value: &str| {
        let text = format!("instance = \"kept\"\n[agents]\nschedules = \"read\"\napprovals = {value}\n");
        std::fs::write(format!("configurations/{name}.toml"), text).expect("toml");
    };
    let expect = |means: AgentApprovals, case: &str| {
        let config = load(Some("p".to_string())).unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!((config.agents.approvals(), config.agents.unknown_approvals()), (means, None), "{case}");
        assert_eq!(config.instance(), "kept", "{case}: the rest of the file");
        assert_eq!(config.agents.schedules(), AgentSchedules::Read, "{case}: the rest of the table");
    };
    std::fs::create_dir_all("configurations").expect("config dir");
    for (below, means) in written {
        file("application", below);
        expect(means, &format!("{below} in the file"));
        for (above, means) in written {
            file("application_p", above);
            expect(means, &format!("{below} in the file, {above} in the profile's"));
            std::fs::remove_file("configurations/application_p.toml").expect("removed");

            let word = above.trim_matches('"');
            std::env::set_var("APP_AGENTS__APPROVALS", word);
            expect(means, &format!("{below} in the file, {word} in the environment"));
            std::env::remove_var("APP_AGENTS__APPROVALS");
        }
    }
}
