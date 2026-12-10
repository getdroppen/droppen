use super::*;
use std::collections::HashMap;

fn parse(url: &str) -> GithubTarget {
    parse_github_url(url).unwrap_or_else(|error| panic!("{url} was refused: {error}"))
}

fn parts(target: &GithubTarget) -> (String, String, String) {
    (target.owner.clone(), target.repo.clone(), target.rest.join("/"))
}

#[test]
fn the_shapes_an_agent_writes_are_accepted() {
    let blob = parse("https://github.com/Octo/example-app/blob/pr-assets/pr-47/sidebar-mac-light.png?raw=true");
    assert_eq!(
        parts(&blob),
        ("Octo".into(), "example-app".into(), "pr-assets/pr-47/sidebar-mac-light.png".into())
    );
    for url in [
        "https://github.com/o/r/blob/main/a.png",
        "https://github.com/o/r/blob/main/a.png?raw=1",
        "https://github.com/o/r/raw/main/a.png",
        "https://github.com/o/r/raw/main/a.png?raw=true",
        "HTTPS://GitHub.com/o/r/blob/main/a.png",
        "https://raw.githubusercontent.com/o/r/main/a.png",
        "https://github.com/o/r/blob/main/a.png#gh-dark-mode-only",
    ] {
        assert_eq!(parts(&parse(url)), ("o".into(), "r".into(), "main/a.png".into()), "{url}");
    }
}

#[test]
fn a_raw_token_is_accepted_and_dropped() {
    let target = parse("https://raw.githubusercontent.com/o/r/main/docs/a.png?token=GHSAT0AAAA");
    assert_eq!(target.rest, ["main", "docs", "a.png"]);
    let endpoint = target.contents_endpoint( "main", "docs/a.png");
    assert!(!endpoint.contains("token") && !endpoint.contains("GHSAT"), "{endpoint}");
}

#[test]
fn segments_are_percent_decoded_once() {
    let target = parse("https://github.com/o/r/blob/main/%E6%88%AA%E5%9B%BE%20one.png");
    assert_eq!(target.rest, ["main", "截图 one.png"]);
}

#[test]
fn other_hosts_and_lookalikes_are_refused() {
    for url in [
        "https://github.com.evil.com/o/r/blob/main/a.png",
        "https://evil.com/github.com/o/r/blob/main/a.png",
        "https://evilgithub.com/o/r/blob/main/a.png",
        "https://github.com:443/o/r/blob/main/a.png",
        "https://user@github.com/o/r/blob/main/a.png",
        "https://api.github.com/repos/o/r/contents/a.png",
        "https://gist.github.com/o/abc/raw/a.png",
        "http://github.com/o/r/blob/main/a.png",
        "file:///etc/passwd",
        "//github.com/o/r/blob/main/a.png",
        "github.com/o/r/blob/main/a.png",
        "https://github.com",
        "",
    ] {
        assert!(parse_github_url(url).is_err(), "{url} was accepted");
    }
}

#[test]
fn traversal_and_hidden_separators_are_refused() {
    for url in [
        "https://github.com/o/r/blob/main/../../../etc/passwd",
        "https://github.com/o/r/blob/main/./a.png",
        "https://github.com/o/r/blob/main/%2e%2e/a.png",
        "https://github.com/o/r/blob/main/a%2Fb.png",
        "https://github.com/o/r/blob/main/a%5Cb.png",
        "https://github.com/o/r/blob/main%2Fx/a.png",
        "https://github.com/o/r/blob/main//a.png",
        "https://github.com/o/r/blob/main/a.png/",
        "https://github.com/o/r/blob/main/a%00.png",
        "https://github.com/o/r/blob/main/a%zz.png",
        "https://github.com/o/r/blob/main/a%E6.png",
        "https://github.com/../r/blob/main/a.png",
        "https://github.com/o/r/blob/main/a b.png",
        "https://github.com/o/r/blob/main/a.png\n",
    ] {
        assert!(parse_github_url(url).is_err(), "{url} was accepted");
    }
}

#[test]
fn other_github_pages_and_query_junk_are_refused() {
    for url in [
        "https://github.com/o/r/tree/main/docs",
        "https://github.com/o/r/blob/main",
        "https://github.com/o/r",
        "https://github.com/user-attachments/assets/6d0b4c1e-0000-4000-8000-000000000000",
        "https://github.com/o/r/assets/1234/6d0b4c1e-0000-4000-8000-000000000000",
        "https://github.com/o/r/blob/main/a.png?raw=false",
        "https://github.com/o/r/blob/main/a.png?raw=true&x=1",
        "https://github.com/o/r/blob/main/a.png?x=1",
        "https://github.com/o/r/blob/main/a.png?token=abc",
        "https://raw.githubusercontent.com/o/r/main/a.png?raw=true",
        "https://raw.githubusercontent.com/o/r/main/a.png?token=a&b=c",
        "https://github.com/o_o/r/blob/main/a.png",
        "https://github.com/o/r%20x/blob/main/a.png",
        "https://github.com/o/r/blob/.hidden/a.png",
        "https://github.com/o/r/blob/a..b/a.png",
        "https://github.com/o/r/blob/x~1/a.png",
    ] {
        assert!(parse_github_url(url).is_err(), "{url} was accepted");
    }
}

#[test]
fn refs_with_slashes_are_tried_shortest_first() {
    let target = parse("https://github.com/o/r/blob/feature/login/docs/a.png");
    assert_eq!(
        target.candidates(),
        [
            ("feature".to_string(), "login/docs/a.png".to_string()),
            ("feature/login".to_string(), "docs/a.png".to_string()),
            ("feature/login/docs".to_string(), "a.png".to_string()),
        ]
    );
    // A full ref name skips the splits that could only name `refs`.
    let full = parse("https://raw.githubusercontent.com/o/r/refs/heads/main/a.png");
    assert_eq!(full.candidates(), [("refs/heads/main".to_string(), "a.png".to_string())]);
    // The walk is capped, and stops at a segment no ref could contain.
    let deep = parse("https://github.com/o/r/blob/a/b/c/d/e/f/g.png");
    assert_eq!(deep.candidates().len(), MAX_REF_SEGMENTS);
    let odd = parse("https://github.com/o/r/blob/main/x:y/a.png");
    assert_eq!(odd.candidates(), [("main".to_string(), "x:y/a.png".to_string())]);
}

#[test]
fn the_endpoint_reencodes_everything_it_carries() {
    let target = parse("https://github.com/o/r/blob/main/%E6%88%AA%E5%9B%BE%3F%23%7Bowner%7D.png");
    let (git_ref, path) = &target.candidates()[0];
    assert_eq!(
        target.contents_endpoint( git_ref, path),
        "repos/o/r/contents/%E6%88%AA%E5%9B%BE%3F%23%7Bowner%7D.png?ref=main"
    );
    assert_eq!(
        target.contents_endpoint( "feature/login", "docs/a b.png"),
        "repos/o/r/contents/docs/a%20b.png?ref=feature%2Flogin"
    );
}

#[test]
fn the_argv_is_a_fixed_vector_with_the_endpoint_last() {
    let endpoint = "repos/o/r/contents/a.png?ref=main";
    assert_eq!(
        gh_args(endpoint),
        [
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            "-H",
            "Accept: application/vnd.github.raw",
            endpoint
        ]
    );
    // An endpoint always starts with `repos/`, so it can never be taken
    // for a flag, and `;`/`$()` in it are just bytes in one argument.
    let hostile = parse("https://github.com/o/r/blob/main/%3B%20rm%20-rf%20%24(id).png");
    let (git_ref, path) = &hostile.candidates()[0];
    let args = gh_args(&hostile.contents_endpoint( git_ref, path));
    assert_eq!(args.len(), 8);
    assert!(args[7].starts_with("repos/") && !args[7].contains(' ') && !args[7].contains(';'));
}

#[test]
fn images_are_sniffed_from_their_bytes() {
    assert_eq!(sniff_image(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some("image/png"));
    assert_eq!(sniff_image(b"\xff\xd8\xff\xe0\0\x10JFIF"), Some("image/jpeg"));
    assert_eq!(sniff_image(b"GIF89a\x01\0"), Some("image/gif"));
    assert_eq!(sniff_image(b"RIFF\x24\0\0\0WEBPVP8 "), Some("image/webp"));
    assert_eq!(sniff_image(b"\0\0\0\x1cftypavif\0\0\0\0avifmif1"), Some("image/avif"));
    assert_eq!(sniff_image(b"\0\0\0\x20ftypmif1\0\0\0\0mif1avifmiaf\0\0\0\0"), Some("image/avif"));
    assert_eq!(sniff_image(b"\0\0\0\x18ftypisom\0\0\0\0isommp41"), None, "an mp4 is not an image");
    assert_eq!(sniff_image(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"), Some("image/svg+xml"));
    assert_eq!(
        sniff_image(b"\xef\xbb\xbf<?xml version=\"1.0\"?>\n<!-- x -->\n<!DOCTYPE svg>\n<svg>"),
        Some("image/svg+xml")
    );
    assert_eq!(sniff_image(b"<html><svg></svg></html>"), None, "an HTML page is not an SVG");
    assert_eq!(sniff_image(b"<svgfoo>"), None);
    assert_eq!(sniff_image(b"{\"message\":\"Not Found\"}"), None);
    assert_eq!(sniff_image(b"version https://git-lfs.github.com/spec/v1\n"), None, "an LFS pointer");
    assert_eq!(sniff_image(b""), None);
}

#[test]
fn gh_failures_map_to_short_reasons() {
    assert_eq!(classify_failure(Some(1), "gh: Not Found (HTTP 404)\n"), MediaError::NotFound);
    assert_eq!(
        classify_failure(Some(1), "gh: No commit found for the ref pr-assets/pr-47 (HTTP 404)\n"),
        MediaError::NotFound
    );
    assert_eq!(
        classify_failure(Some(1), "gh: Bad credentials (HTTP 401)"),
        MediaError::Unavailable(GH_REJECTED)
    );
    assert_eq!(
        classify_failure(Some(4), "To get started with GitHub CLI, please run:  gh auth login"),
        MediaError::Unavailable(GH_LOGGED_OUT)
    );
    assert_eq!(
        classify_failure(Some(1), "gh: Resource protected by organization SAML enforcement (HTTP 403)"),
        MediaError::Upstream("GitHub answered HTTP 403".into()),
        "GitHub's own sentence stays in the log"
    );
    assert_eq!(
        classify_failure(Some(1), "error connecting to api.github.com"),
        MediaError::Upstream("gh failed".into())
    );
    let api = MediaError::Unavailable(GH_MISSING).into_api();
    assert_eq!(api.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(api.body()["error"], GH_MISSING);
}

/// Answers from a table, and remembers what it was asked.
struct Table {
    answers: HashMap<String, Result<Bytes, MediaError>>,
    asked: Mutex<Vec<String>>,
}

impl Table {
    fn new(answers: &[(&str, Result<&'static [u8], MediaError>)]) -> Self {
        Self {
            answers: answers
                .iter()
                .map(|(endpoint, answer)| (endpoint.to_string(), answer.clone().map(Bytes::from_static)))
                .collect(),
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl Fetch for Table {
    fn fetch(&self, endpoint: &str) -> impl Future<Output = Result<Bytes, MediaError>> + Send {
        self.asked.lock().unwrap().push(endpoint.to_string());
        let answer = self.answers.get(endpoint).cloned().unwrap_or(Err(MediaError::NotFound));
        async move { answer }
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

#[tokio::test]
async fn a_slash_ref_is_found_by_lengthening_it() {
    let target = parse("https://github.com/o/r/blob/feature/login/a.png");
    let table = Table::new(&[("repos/o/r/contents/a.png?ref=feature%2Flogin", Ok(PNG))]);
    let image = target.fetch_image(&table).await.expect("found");
    assert_eq!(image.mime, "image/png");
    assert_eq!(
        *table.asked.lock().unwrap(),
        [
            "repos/o/r/contents/login/a.png?ref=feature",
            "repos/o/r/contents/a.png?ref=feature%2Flogin"
        ]
    );
}

#[tokio::test]
async fn the_common_case_costs_one_call() {
    let target = parse("https://github.com/Octo/example-app/blob/pr-assets/pr-47/sidebar-mac-light.png?raw=true");
    let table = Table::new(&[(
        "repos/Octo/example-app/contents/pr-47/sidebar-mac-light.png?ref=pr-assets",
        Ok(PNG),
    )]);
    assert!(target.fetch_image(&table).await.is_ok());
    assert_eq!(table.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_non_image_or_a_hard_failure_stops_the_walk() {
    let target = parse("https://github.com/o/r/blob/main/a/b.png");
    let text = Table::new(&[("repos/o/r/contents/a/b.png?ref=main", Ok(b"<!doctype html><p>hi"))]);
    assert_eq!(target.fetch_image(&text).await.unwrap_err(), MediaError::NotAnImage);

    let down = Table::new(&[("repos/o/r/contents/a/b.png?ref=main", Err(MediaError::Unavailable(GH_LOGGED_OUT)))]);
    assert_eq!(target.fetch_image(&down).await.unwrap_err(), MediaError::Unavailable(GH_LOGGED_OUT));
    assert_eq!(down.asked.lock().unwrap().len(), 1, "no point trying a longer ref without a login");

    let missing = Table::new(&[]);
    assert_eq!(target.fetch_image(&missing).await.unwrap_err(), MediaError::NotFound);
    assert_eq!(missing.asked.lock().unwrap().len(), 2);
}

#[test]
fn the_cache_expires_and_evicts_least_recently_used() {
    let image = |n: usize| Image {
        bytes: Bytes::from(vec![0u8; n]),
        mime: "image/png",
    };
    let start = Instant::now();
    let mut cache = ImageCache::default();
    cache.put("a".into(), image(1), start);
    assert!(cache.get("a", start + CACHE_TTL / 2).is_some());
    assert!(cache.get("a", start + CACHE_TTL).is_none(), "expired");

    let mut cache = ImageCache::default();
    for n in 0..CACHE_MAX_ENTRIES {
        cache.put(format!("k{n}"), image(1), start);
    }
    assert!(cache.get("k0", start).is_some(), "touching k0 makes k1 the oldest");
    cache.put("new".into(), image(1), start);
    assert!(cache.get("k0", start).is_some());
    assert!(cache.get("k1", start).is_none());

    let mut cache = ImageCache::default();
    cache.put("big1".into(), image(CACHE_MAX_BYTES / 2 + 1), start);
    cache.put("big2".into(), image(CACHE_MAX_BYTES / 2 + 1), start);
    assert!(cache.get("big1", start).is_none(), "evicted for size");
    assert!(cache.get("big2", start).is_some());
}
