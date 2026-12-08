use super::*;

const ESC: char = '\u{1b}';
const BEL: char = '\u{7}';

fn token() -> String {
    format!("sk-ant-oat01-{}", "A".repeat(70))
}

/// A long token, so a wrap can cut it somewhere plausible.
fn long_token() -> String {
    format!("sk-ant-oat01-{}", "AbCd_1234-".repeat(9))
}

/// The reading the screen literally showed.
fn printed(found: Option<TokenMatch>) -> Option<String> {
    found.map(|m| m.printed().to_string())
}

/// A capture whose two readings are the truncated line and the whole token.
fn wrapped_capture() -> TokenMatch {
    let token = long_token();
    let mut scanner = TokenScanner::default();
    let found = scanner
        .push(&format!("{}{ESC}[2mStore this token somewhere safe{ESC}[0m\r\r\n", hard_wrap(&token, 80)))
        .expect("a token");
    assert_eq!(found.candidates().len(), 2);
    found
}

/// Play a fixed list of verdicts, one per check, and record what was asked.
fn scripted(verdicts: Vec<Verdict>) -> (impl Fn(String) -> std::future::Ready<Verdict>, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::new(Mutex::new(verdicts.into_iter()));
    let seen = asked.clone();
    let check = move |candidate: String| {
        seen.lock().expect("asked").push(candidate);
        let verdict = queue.lock().expect("queue").next().expect("one verdict per check");
        std::future::ready(verdict)
    };
    (check, asked)
}

fn decide(found: &TokenMatch, verdicts: Vec<Verdict>) -> (Result<Reading, String>, Vec<String>) {
    let (check, asked) = scripted(verdicts);
    let outcome = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
        .block_on(choose_reading(found, check));
    let asked = asked.lock().expect("asked").clone();
    (outcome, asked)
}

/// Break `text` into `cols`-wide lines the way the CLI's own wrapper does.
fn hard_wrap(text: &str, cols: usize) -> String {
    text.as_bytes()
        .chunks(cols)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("\r\r\n")
}

#[test]
fn the_scanner_finds_a_token_split_across_two_chunks() {
    let token = token();
    let body = &token["sk-ant-oat01-".len()..];
    let mut scanner = TokenScanner::default();
    assert_eq!(printed(scanner.push(&format!("token: sk-ant-oat01-{}", &body[..30]))), None);
    // A trailing newline is not the end of the token: the next line could be
    // the rest of it, so the reading only settles once real text follows.
    assert_eq!(printed(scanner.push(&format!("{}\r\n", &body[30..]))), None);
    assert_eq!(printed(scanner.push("Store this token somewhere safe\r\n")), Some(token));
}

#[test]
fn a_whole_token_is_only_trusted_once_something_follows_it() {
    let token = token();
    let mut scanner = TokenScanner::default();
    // Still streaming: the tail could be more token, so nothing is claimed yet.
    assert_eq!(printed(scanner.push(&format!("token: {token}"))), None);
    // Nothing more is coming, so the last look takes it.
    assert_eq!(printed(scanner.flush()), Some(token));
}

#[test]
fn an_ansi_wrapped_hint_right_after_the_token_is_not_spliced_onto_it() {
    // The regression this module's escape handling exists for: deleting the
    // escapes joined "Store this token…" to the token and produced an
    // account whose every request 401'd.
    let token = token();
    let mut scanner = TokenScanner::default();
    let chunk = format!("{token}{ESC}[2m{ESC}[3mStore this token somewhere safe{ESC}[0m\r\n");
    assert_eq!(printed(scanner.push(&chunk)), Some(token));
}

/// The 401 this module's rejoining exists for.
///
/// `claude setup-token` hard-wraps at the pty's width, and before
/// [`WIZARD_SIZE`] that width was whatever browser pane last attached. A
/// token printed into an 80-column terminal arrives as two lines, and taking
/// the first one stores a credential exactly as plausible as a whole one,
/// which 401s forever.
#[test]
fn a_token_the_terminal_wrapped_is_offered_whole_as_well_as_short() {
    let token = long_token();
    let mut scanner = TokenScanner::default();
    let chunk = format!("{}{ESC}[2mStore this token somewhere safe{ESC}[0m\r\r\n", hard_wrap(&token, 80));

    let found = scanner.push(&chunk).expect("a token");
    assert_eq!(found.candidates().len(), 2, "{:?}", found.candidates());
    assert_eq!(found.printed().len(), 80, "the screen says 80 characters, so that is the first reading");
    assert_eq!(
        found.candidates()[1],
        token,
        "and the rejoined token is there for the live check to promote"
    );
}

/// A phone-width pane wraps the same token three times over — and none of the
/// three lines is long enough to be mistaken for a whole token, so the
/// rejoined reading is the only one there is.
#[test]
fn a_token_wrapped_more_than_once_is_read_whole() {
    let token = long_token();
    let mut scanner = TokenScanner::default();
    let chunk = format!("{}{ESC}[2mStore this token somewhere safe{ESC}[0m\r\r\n", hard_wrap(&token, 40));

    let found = scanner.push(&chunk).expect("a token");
    assert_eq!(found.candidates(), [token], "{:?}", found.candidates());
}

/// A blank line is a paragraph break, not a wrap.
#[test]
fn a_paragraph_after_the_token_is_never_joined_onto_it() {
    let token = token();
    let mut scanner = TokenScanner::default();
    let chunk = format!("{token}\r\n\r\nStore this token somewhere safe\r\n");
    let found = scanner.push(&chunk).expect("a token");
    assert_eq!(found.candidates(), [token]);
}

#[test]
fn a_short_body_is_not_mistaken_for_a_token() {
    let mut scanner = TokenScanner::default();
    assert_eq!(printed(scanner.push("sk-ant-oat01-tooshort\r\n")), None);
    assert_eq!(printed(scanner.push(&format!("sk-ant-oat01-{}\r\n", "B".repeat(59)))), None);
    assert_eq!(printed(scanner.flush()), None, "nor are two short ones glued together");
}

#[test]
fn the_buffer_never_grows_past_the_scan_cap() {
    let mut scanner = TokenScanner::default();
    for _ in 0..8 {
        // Multi-byte, so a naive byte cut would land mid-character.
        assert_eq!(printed(scanner.push(&"é".repeat(16 * 1024))), None);
    }
    assert!(scanner.buffer.len() <= SCAN_CAP + 4, "buffer grew to {}", scanner.buffer.len());
}

/// The URL is printed as a terminal hyperlink whose *visible* text is
/// wrapped to the pty's width; the escape carries the whole thing.
#[test]
fn the_authorization_url_is_taken_from_the_hyperlink_whole() {
    let url = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a&scope=user%3Ainference&state=EDR4cIjOHOlb";
    let visible = hard_wrap(url, 80);
    let mut scanner = TokenScanner::default();
    scanner.push(&format!(
        "Browser didn't open? Use the url below\r\n{ESC}]8;id=xf3kl4;{url}{BEL}{visible}{ESC}]8;;{BEL}\r\n"
    ));
    assert_eq!(scanner.auth_url().as_deref(), Some(url));
}

/// No hyperlink: the URL is read off the screen, but only when a whole one is
/// on the screen to read.
#[test]
fn a_url_with_no_hyperlink_is_read_off_one_line() {
    let url = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a&scope=user%3Ainference&state=EDR4cIjOHOlb";
    let printed = format!("Use the url below\r\n{url}\r\n\r\nPaste code here if prompted >\r\n");
    assert_eq!(find_auth_url(&printed).as_deref(), Some(url));
}

/// The shape that made rejoining a URL indefensible: the CLI prints its
/// prompt on the very next line, with no blank line between. "Paste" joins
/// across that break exactly as a wrapped continuation would, and the result
/// is a URL the user is told to go and authorize that leads nowhere.
///
/// So a wrapped URL is reported as nothing, and the UI keeps waiting — the
/// terminal is one disclosure away, and half a URL is worse than none.
#[test]
fn a_url_the_terminal_wrapped_is_never_guessed_at() {
    let url = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a&scope=user%3Ainference&state=EDR4cIjOHOlb";
    let glued = format!("{}\r\nPaste code here if prompted > ", hard_wrap(url, 80));
    assert_eq!(find_auth_url(&glued), None, "a word from the next line must never join the URL");

    // The same refusal when the continuation really is the rest of the URL:
    // nothing on the screen says which of the two this is.
    let wrapped = format!("{}\r\n\r\nPaste code here if prompted > ", hard_wrap(url, 80));
    assert_eq!(find_auth_url(&wrapped), None);

    // …and the hyperlink, which carries the URL whole, is unaffected by any
    // of it: that is the path the real CLI takes.
    let linked = format!("{ESC}]8;id=1;{url}{BEL}{}{ESC}]8;;{BEL}\r\nPaste code here > ", hard_wrap(url, 80));
    assert_eq!(find_auth_url(&linked).as_deref(), Some(url));
}

#[test]
fn half_a_hyperlink_is_not_a_url() {
    let partial = format!("{ESC}]8;id=1;https://claude.com/cai/oauth/authorize?code=true");
    assert_eq!(find_auth_url(&partial), None, "the sequence has not been terminated yet");
    assert_eq!(find_auth_url("nothing here"), None);
    assert_eq!(
        find_auth_url(&format!("{ESC}]8;;https://example.com/docs{BEL}docs{ESC}]8;;{BEL}")),
        None,
        "some other link the CLI printed is not the one to authorize"
    );
}

#[test]
fn every_browser_opener_is_shadowed_by_a_no_op() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    let vars = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(stub_browser_openers(&bin))
        .expect("stubs");

    let env: std::collections::BTreeMap<_, _> = vars.into_iter().collect();
    assert!(
        env["PATH"].starts_with(&format!("{}:", bin.display())),
        "the stubs have to win over the real openers: {}",
        env["PATH"]
    );
    assert_eq!(env["BROWSER"], bin.join("open").to_string_lossy());
    for name in BROWSER_OPENERS {
        let stub = bin.join(name);
        assert!(stub.is_file(), "{name} is not shadowed");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&stub).expect("stat").permissions().mode() & 0o111;
            assert_ne!(mode, 0, "{name} is not executable, so the real one would be found");
        }
    }
}

#[test]
fn the_reading_anthropic_accepts_is_the_one_stored() {
    let found = wrapped_capture();
    let (outcome, asked) = decide(&found, vec![Verdict::Invalid("401".into()), Verdict::Valid]);
    assert_eq!(outcome.expect("stored").token, long_token());
    assert_eq!(asked.len(), 2, "the truncated reading is tried first and turned down");
}

/// The path that would otherwise write a known-bad token to disk: the
/// truncated reading is *refused*, and the check on the whole one then hits a
/// 429. A fallback to "what the screen said" would store the very reading
/// Anthropic had just rejected.
#[test]
fn a_refused_reading_never_becomes_the_fallback_for_a_check_that_could_not_run() {
    let found = wrapped_capture();
    let (outcome, asked) = decide(&found, vec![Verdict::Invalid("401".into()), Verdict::Unverifiable("429".into())]);
    let error = outcome.expect_err("nothing may be stored");
    assert!(error.contains("429"), "the reason the user has to act on: {error}");
    assert!(error.contains("run the wizard again"), "{error}");
    assert_eq!(asked.len(), 2);
    assert_ne!(error, found.printed(), "and certainly not the truncated reading");
}

/// The re-authorization case: the account's quota ran out, so the very first
/// check comes back 429. With two readings on the table there is nothing to
/// choose between them, and a coin flip here is a silent 401 later.
#[test]
fn an_unrunnable_check_stores_nothing_when_the_readings_disagree() {
    let found = wrapped_capture();
    let (outcome, asked) = decide(&found, vec![Verdict::Unverifiable("rate-limited".into())]);
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(asked.len(), 1, "a second probe would break the same way");
}

/// …but one unambiguous reading on a machine that cannot check anything is
/// the machine's problem, not the token's.
#[test]
fn an_unrunnable_check_still_stores_the_only_reading_there_is() {
    let mut scanner = TokenScanner::default();
    let found = scanner.push(&format!("{}{ESC}[2mStore this{ESC}[0m\r\n", token())).expect("a token");
    assert_eq!(found.candidates().len(), 1);
    let (outcome, _) = decide(&found, vec![Verdict::Unverifiable("no CLI".into())]);
    let stored = outcome.expect("stored");
    assert_eq!(stored.token, token());
    assert_eq!(stored.unverified.as_deref(), Some("no CLI"), "and the reply says nobody vouched for it");
}

#[test]
fn every_reading_being_refused_reports_the_refusal() {
    let found = wrapped_capture();
    let (outcome, asked) = decide(
        &found,
        vec![Verdict::Invalid("first".into()), Verdict::Invalid("the token was refused: 401".into())],
    );
    assert_eq!(outcome.expect_err("refused"), "the token was refused: 401");
    assert_eq!(asked.len(), 2);
}

#[test]
fn a_reused_capture_reports_the_flag_and_a_fresh_one_omits_it() {
    let captures = Captures::new();
    captures.insert("c1".to_string(), "t1".to_string(), PathBuf::from("/tmp/c1"));
    assert_eq!(captures.status("c1").expect("status").status, SetupTokenState::Pending);
    assert!(captures.status("c1").expect("status").reused.is_none());
    assert!(captures.status("c1").expect("status").auth_url.is_none());

    captures.saw_auth_url("c1", "https://claude.com/cai/oauth/authorize?x=1".to_string());
    assert_eq!(
        captures.status("c1").expect("status").auth_url,
        Optional(Some("https://claude.com/cai/oauth/authorize?x=1".to_string()))
    );

    captures.captured("c1", "acc".to_string(), true, None);
    let status = captures.status("c1").expect("status");
    assert_eq!(status.status, SetupTokenState::Captured);
    assert_eq!(status.reused, Optional(Some(true)));
    assert_eq!(status.account_id, Optional(Some("acc".to_string())));

    // A stored token stays `captured` however the CLI then went away.
    captures.note_exit("c1", 0);
    assert_eq!(captures.status("c1").expect("status").status, SetupTokenState::Captured);
    assert!(captures.status("c1").expect("status").exit_code.is_none());

    captures.remove("c1");
    assert!(captures.status("c1").is_none());
    assert!(captures.is_empty());
}

#[test]
fn a_capture_that_never_saw_a_token_reports_the_exit_code() {
    let captures = Captures::new();
    captures.insert("c2".to_string(), "t2".to_string(), PathBuf::from("/tmp/c2"));
    captures.note_exit("c2", 3);
    let status = captures.status("c2").expect("status");
    assert_eq!(status.status, SetupTokenState::Exited);
    assert_eq!(status.exit_code, Optional(Some(3)));
}
