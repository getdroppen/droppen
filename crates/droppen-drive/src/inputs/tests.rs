use super::*;
use droppen_sessions::util::{make_item, FileRef};

/// The cases the web client is tested against too; see `corpus.json`.
#[derive(Deserialize)]
struct Corpus {
    items: Vec<ItemCase>,
    transcripts: Vec<TranscriptCase>,
}

/// One item, and the input it is (`None`: no input at all).
#[derive(Deserialize)]
struct ItemCase {
    case: String,
    item: CorpusItem,
    input: Option<Expected>,
}

/// A transcript, how many inputs of each origin it holds, and what each
/// origin's list is.
#[derive(Deserialize)]
struct TranscriptCase {
    case: String,
    items: Vec<CorpusItem>,
    counts: InputCounts,
    inputs: ByOrigin,
}

#[derive(Deserialize)]
struct ByOrigin {
    person: Vec<Expected>,
    peer: Vec<Expected>,
}

/// An item as the corpus writes it: attachments as counts.
#[derive(Deserialize)]
struct CorpusItem {
    role: Role,
    kind: ItemKind,
    text: String,
    at: Option<String>,
    #[serde(default)]
    images: usize,
    #[serde(default)]
    files: usize,
}

/// An input as the corpus expects it. An item case has no `index` (it is 0)
/// or `at` (it has none), and only a transcript's input says nothing of its
/// origin (the list it is in does).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Expected {
    index: Option<usize>,
    at: Option<String>,
    origin: Option<InputOrigin>,
    preview: String,
    more: bool,
    #[serde(default)]
    images: usize,
    #[serde(default)]
    files: usize,
    from_name: Option<String>,
    from_ref: Option<String>,
}

impl CorpusItem {
    fn item(&self) -> TranscriptItem {
        let mut item = make_item(self.role, self.kind, &self.text, self.at.as_deref());
        // The text as the wire carries it, which a client's tests take as it
        // is: a parser trims, so a text it would change is one no item has.
        assert_eq!(item.text, self.text, "a corpus text is as an item holds it");
        if self.images > 0 {
            item.images = Some((0..self.images).map(|n| format!("/uploads/image-{n}.png")).collect());
        }
        if self.files > 0 {
            item.files = Some(
                (0..self.files)
                    .map(|n| FileRef {
                        name: format!("notes-{n}.txt"),
                        path: format!("/uploads/notes-{n}.txt"),
                    })
                    .collect(),
            );
        }
        item
    }
}

impl Expected {
    fn input(&self) -> SessionInput {
        SessionInput {
            index: self.index.unwrap_or(0),
            at: Nullable(self.at.clone()),
            preview: self.preview.clone(),
            more: self.more,
            images: self.images,
            files: self.files,
            from_name: Optional(self.from_name.clone()),
            from_ref: Optional(self.from_ref.clone()),
        }
    }
}

fn corpus() -> Corpus {
    serde_json::from_str(include_str!("corpus.json")).expect("the corpus is valid JSON of its own shape")
}

fn request(origin: Option<InputOrigin>, before: Option<usize>, limit: usize) -> InputsRequest {
    InputsRequest { origin, before, limit }
}

fn answer(items: &[TranscriptItem], request: InputsRequest) -> SessionInputs {
    SessionInputs::answer(items, "sig-1".to_string(), request)
}

fn person(text: &str, at: Option<&str>) -> TranscriptItem {
    make_item(Role::User, ItemKind::Text, text, at)
}

fn reply(text: &str) -> TranscriptItem {
    make_item(Role::Assistant, ItemKind::Text, text, None)
}

fn peer(from: &str, text: &str) -> TranscriptItem {
    person(
        &format!("<cross-session-message from=\"{from}\" from-name=\"Sender\">\n\n{text}\n</cross-session-message>"),
        None,
    )
}

fn indices(answer: &SessionInputs) -> Vec<usize> {
    answer.inputs.iter().map(|input| input.index).collect()
}

/// `n` prompts, each answered: the prompts at the even indices.
fn conversation(n: usize) -> Vec<TranscriptItem> {
    (0..n)
        .flat_map(|i| [person(&format!("prompt {i}"), None), reply(&format!("answer {i}"))])
        .collect()
}

#[test]
fn every_corpus_item_is_told_apart_and_previewed_as_the_web_client_does() {
    let corpus = corpus();
    assert!(corpus.items.len() > 30, "the corpus is all there");
    for case in &corpus.items {
        let item = case.item.item();
        let origin = case
            .input
            .as_ref()
            .map(|expected| expected.origin.expect("an item case names its origin"));
        assert_eq!(origin_of(&item), origin, "{}", case.case);
        let listed = answer(std::slice::from_ref(&item), request(origin, None, DEFAULT_LIMIT));
        let counts = InputCounts {
            person: usize::from(origin == Some(InputOrigin::Person)),
            peer: usize::from(origin == Some(InputOrigin::Peer)),
        };
        assert_eq!(listed.counts, counts, "{}", case.case);
        let expected: Vec<SessionInput> = case.input.iter().map(Expected::input).collect();
        assert_eq!(listed.inputs, expected, "{}", case.case);
        assert!(!listed.truncated, "{}", case.case);
    }
}

#[test]
fn every_corpus_transcript_lists_each_origins_inputs() {
    let corpus = corpus();
    for case in &corpus.transcripts {
        let items: Vec<TranscriptItem> = case.items.iter().map(CorpusItem::item).collect();
        let listed = answer(&items, request(None, None, DEFAULT_LIMIT));
        assert_eq!(listed.counts, case.counts, "{}", case.case);
        assert_eq!(listed.origin, case.counts.default_origin(), "{}", case.case);
        assert_eq!(listed.total_items, items.len(), "{}", case.case);
        for (origin, expected) in [(InputOrigin::Person, &case.inputs.person), (InputOrigin::Peer, &case.inputs.peer)] {
            let listed = answer(&items, request(Some(origin), None, DEFAULT_LIMIT));
            assert_eq!(listed.origin, origin);
            let expected: Vec<SessionInput> = expected.iter().map(Expected::input).collect();
            assert_eq!(listed.inputs, expected, "{} ({origin:?})", case.case);
            assert!(!listed.truncated, "{}", case.case);
        }
    }
}

#[test]
fn the_persons_inputs_are_listed_unless_there_are_none() {
    assert_eq!(InputCounts { person: 1, peer: 9 }.default_origin(), InputOrigin::Person);
    assert_eq!(InputCounts { person: 0, peer: 9 }.default_origin(), InputOrigin::Peer);
    assert_eq!(InputCounts::default().default_origin(), InputOrigin::Peer, "nothing either way");

    let items = vec![peer("acp/a", "do it"), reply("done"), peer("acp/b", "and this")];
    let listed = answer(&items, request(None, None, DEFAULT_LIMIT));
    assert_eq!((listed.origin, indices(&listed)), (InputOrigin::Peer, vec![0, 2]));
    let asked = answer(&items, request(Some(InputOrigin::Person), None, DEFAULT_LIMIT));
    assert_eq!(
        (asked.origin, asked.inputs.len(), asked.truncated),
        (InputOrigin::Person, 0, false),
        "asked for, even when empty"
    );

    let empty = answer(&[], request(None, None, DEFAULT_LIMIT));
    assert_eq!(
        (empty.counts, empty.total_items, empty.inputs.len(), empty.truncated),
        (InputCounts::default(), 0, 0, false)
    );
}

#[test]
fn a_page_is_the_newest_inputs_before_before() {
    let items = conversation(50);
    let newest = answer(&items, request(None, None, 5));
    assert_eq!(indices(&newest), vec![90, 92, 94, 96, 98], "the newest five, ascending");
    assert!(newest.truncated, "older ones come first");
    assert_eq!(newest.counts.person, 50, "the count is of the whole transcript");
    assert_eq!(newest.total_items, 100);

    let older = answer(&items, request(None, Some(90), 5));
    assert_eq!(indices(&older), vec![80, 82, 84, 86, 88]);
    assert_eq!(older.counts.person, 50, "whatever the page");

    let first = answer(&items, request(None, Some(1), 5));
    assert_eq!((indices(&first), first.truncated), (vec![0], false));
    let none = answer(&items, request(None, Some(0), 5));
    assert_eq!((none.inputs.len(), none.truncated), (0, false));
    let past = answer(&items, request(None, Some(1_000), 5));
    assert_eq!(indices(&past), indices(&newest), "a `before` past the end is no bound");
    let between = answer(&items, request(None, Some(91), 2));
    assert_eq!(indices(&between), vec![88, 90], "`before` need not be an input's index");

    let counted = answer(&items, request(None, None, 0));
    assert_eq!(
        (counted.inputs.len(), counted.truncated, counted.counts.person),
        (0, true, 50),
        "a count alone"
    );
    let all = answer(&items, request(None, None, MAX_LIMIT));
    assert_eq!((all.inputs.len(), all.truncated), (50, false));
    let exactly = answer(&items, request(None, None, 50));
    assert_eq!(
        (exactly.inputs.len(), exactly.truncated),
        (50, false),
        "a full page is not a truncated one"
    );
}

/// Paging back by the first index of every page lists each input once,
/// whichever cap ends a page.
fn page_through(items: &[TranscriptItem], limit: usize) -> Vec<usize> {
    let mut seen: Vec<usize> = Vec::new();
    let mut before = None;
    loop {
        let page = answer(items, request(None, before, limit));
        let json = serde_json::to_vec(&page).expect("serializes");
        assert!(json.len() <= MAX_BYTES, "{} bytes", json.len());
        assert!(!page.inputs.is_empty() || !page.truncated, "a truncated page always moves on");
        let mut indices = indices(&page);
        indices.append(&mut seen);
        seen = indices;
        if !page.truncated {
            return seen;
        }
        before = page.inputs.first().map(|input| input.index);
    }
}

#[test]
fn paging_back_lists_every_input_once() {
    let items = conversation(23);
    let every: Vec<usize> = (0..23).map(|i| 2 * i).collect();
    for limit in [1, 2, 5, 22, 23, 300] {
        assert_eq!(page_through(&items, limit), every, "limit {limit}");
    }
}

#[test]
fn an_answer_stays_under_its_byte_cap() {
    // Every preview character a control character, which JSON writes as six
    // bytes: about 850 bytes an input, so the bytes cap a page of 1000 long
    // before its limit does.
    let heavy = "\u{1}".repeat(300);
    let items: Vec<TranscriptItem> = (0..1000).map(|_| person(&heavy, None)).collect();
    let page = answer(&items, request(None, None, MAX_LIMIT));
    let json = serde_json::to_vec(&page).expect("serializes");
    assert!(json.len() <= MAX_BYTES, "{} bytes", json.len());
    assert!(
        page.truncated && page.inputs.len() > 100 && page.inputs.len() < 1000,
        "{}",
        page.inputs.len()
    );
    assert_eq!(page.inputs.last().map(|input| input.index), Some(999), "the newest");
    // The next older input, and its comma, would not have fit: the answer was
    // weighed with `truncated: false`, a byte longer than what it says now.
    let one_more = json_len(&page.inputs[0]) + 1;
    assert!(json.len() + 1 + one_more > MAX_BYTES, "as many as fit: {} + {one_more}", json.len());
    assert_eq!(page_through(&items, MAX_LIMIT), (0..1000).collect::<Vec<_>>());
}

#[test]
fn a_timestamp_or_a_ref_too_long_to_be_one_is_left_out() {
    let stamp = "2026-03-01T09:00:00.000Z";
    let long = "t".repeat(VALUE_CHARS + 1);
    let fits = "t".repeat(VALUE_CHARS);
    let items = vec![
        person("a", Some(stamp)),
        reply("x"),
        person("b", Some(&long)),
        reply("x"),
        person("c", Some(&fits)),
    ];
    let listed = answer(&items, request(None, None, DEFAULT_LIMIT));
    let at: Vec<Option<&str>> = listed.inputs.iter().map(|input| input.at.0.as_deref()).collect();
    assert_eq!(at, vec![Some(stamp), None, Some(fits.as_str())]);

    let far = format!("acp/{}", "r".repeat(VALUE_CHARS));
    let listed = answer(&[peer(&far, "hi"), peer("acp/near", "hi")], request(None, None, DEFAULT_LIMIT));
    let refs: Vec<Option<&str>> = listed.inputs.iter().map(|input| input.from_ref.as_deref()).collect();
    assert_eq!(refs, vec![None, Some("acp/near")]);
    assert_eq!(listed.inputs[0].from_name.as_deref(), Some("Sender"), "the name stays");
}

#[test]
fn one_input_written_across_before_is_listed_whole() {
    let at = Some("2026-03-01T09:00:00.000Z");
    let items = vec![
        reply("x"),
        person("context", at),
        person("the question", at),
        person("and a detail", at),
        reply("y"),
    ];
    let listed = answer(&items, request(None, Some(2), DEFAULT_LIMIT));
    assert_eq!(indices(&listed), vec![1], "its first block is before `before`");
    assert_eq!((listed.inputs[0].preview.as_str(), listed.inputs[0].more), ("context", true));
    let before_it = answer(&items, request(None, Some(1), DEFAULT_LIMIT));
    assert!(before_it.inputs.is_empty());
    assert_eq!(listed.counts.person, 1, "one input");
}

#[test]
fn a_preview_is_cut_on_characters_whatever_their_bytes() {
    // Two-, three- and four-byte characters, and a combining mark, around
    // every position the cut can fall on.
    let alphabet = ["é", "e\u{301}", "界", "🚀", "👩\u{200d}💻", "a"];
    for len in 130..150 {
        for (n, start) in alphabet.iter().enumerate() {
            let text: String = alphabet.iter().cycle().skip(n).take(len).copied().collect::<String>() + start;
            let clipped = Clipped::of(&text, PREVIEW_LINES, PREVIEW_CHARS);
            let chars = clipped.text.chars().count();
            assert!(chars <= PREVIEW_CHARS, "{chars}");
            assert_eq!(clipped.more, text.chars().count() > PREVIEW_CHARS, "{len}/{n}");
            assert!(text.starts_with(clipped.text.trim_end_matches('…')), "a prefix of the text");
        }
    }
    assert_eq!(
        Clipped::of("abc", 4, 1),
        Clipped {
            text: "…".into(),
            more: true
        }
    );
    assert_eq!(
        Clipped::of("abc", 4, 3),
        Clipped {
            text: "abc".into(),
            more: false
        }
    );
    assert_eq!(
        Clipped::of("abcd", 4, 3),
        Clipped {
            text: "ab…".into(),
            more: true
        }
    );
    assert_eq!(Clipped::of("", 4, 3), Clipped::default());
    assert_eq!(Clipped::of(" \n\t\n\u{3000}", 4, 3), Clipped::default(), "blank lines say nothing");
    assert_eq!(
        Clipped::of("a\nb", 1, 3),
        Clipped {
            text: "a".into(),
            more: true
        },
        "a dropped line is more"
    );
}

#[test]
fn whitespace_is_what_javascript_takes_for_it() {
    for c in [
        '\t', '\n', '\u{0B}', '\u{0C}', '\r', ' ', '\u{A0}', '\u{1680}', '\u{2000}', '\u{200A}', '\u{2028}', '\u{2029}', '\u{202F}', '\u{205F}',
        '\u{3000}', '\u{FEFF}',
    ] {
        assert!(is_js_space(c), "{:?}", c);
    }
    for c in ['\u{85}', '\u{200B}', '\u{180E}', 'a', '_', '>'] {
        assert!(!is_js_space(c), "{:?}", c);
    }
    assert!('\u{85}'.is_whitespace() && !'\u{FEFF}'.is_whitespace(), "where Rust's own differs");
}

#[test]
fn the_answer_has_the_shape_the_contract_documents() {
    let items = vec![
        person("hello", Some("2026-03-01T09:00:00.000Z")),
        peer("acp/a", "from afar"),
        person("again", None),
    ];
    let json = serde_json::to_value(answer(&items, request(None, None, DEFAULT_LIMIT))).expect("json");
    assert_eq!(json["sig"], "sig-1");
    assert_eq!(json["totalItems"], 3);
    assert_eq!(json["counts"], serde_json::json!({"person": 2, "peer": 1}));
    assert_eq!(json["origin"], "person");
    assert_eq!(json["truncated"], false);
    assert_eq!(
        json["inputs"][0],
        serde_json::json!({"index": 0, "at": "2026-03-01T09:00:00.000Z", "preview": "hello", "more": false, "images": 0, "files": 0}),
        "no sender on the person's"
    );
    assert!(json["inputs"][1]["at"].is_null(), "null, not absent");
    let peers = serde_json::to_value(answer(&items, request(Some(InputOrigin::Peer), None, DEFAULT_LIMIT))).expect("json");
    assert_eq!(peers["origin"], "peer");
    assert_eq!(peers["inputs"][0]["fromName"], "Sender");
    assert_eq!(peers["inputs"][0]["fromRef"], "acp/a");
    assert_eq!(peers["inputs"][0]["preview"], "from afar");
}
