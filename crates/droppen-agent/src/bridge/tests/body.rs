//! A body is taken in up to its route's cap, checked before each piece is
//! added. The transcription route's cap is its own and answered with its
//! own code; every other route keeps the bridge's.

use std::collections::VecDeque;
use std::future::Future;

use droppen_proto::bridge::{self, Kind};
use droppen_proto::driver::StreamEvent;

use super::super::body::{add, read_body, Body, Events, MAX_BODY};
use super::super::{body_cap, TRANSCRIBE_BODY_MAX};

/// A stream's events, as a test lists them.
struct Listed(VecDeque<StreamEvent>);

impl Events for Listed {
    fn next_event(&mut self) -> impl Future<Output = Option<StreamEvent>> + Send {
        let next = self.0.pop_front();
        async move { next }
    }
}

/// A body of `size` bytes sent in pieces of 64 KiB, then `End`.
fn sent(size: usize) -> Listed {
    let piece = vec![7u8; 64 * 1024];
    let mut events = VecDeque::new();
    let mut left = size;
    while left > 0 {
        let n = left.min(piece.len());
        events.push_back(StreamEvent::Data(bridge::message(Kind::Binary, &piece[..n])));
        left -= n;
    }
    events.push_back(StreamEvent::Data(bridge::message(Kind::End, &[])));
    Listed(events)
}

/// Another `blob` route is not held to the recording's cap: 5 MiB passes.
#[tokio::test]
async fn another_blob_route_still_takes_5_mib() {
    for route in ["/api/uploads", "/api/fs/upload"] {
        let cap = body_cap("POST", route);
        assert_eq!((cap.max, cap.too_large()), (MAX_BODY, None), "{route}");
        let body = read_body(&mut sent(5 * 1024 * 1024), cap.max).await;
        assert!(matches!(&body, Body::Whole(bytes) if bytes.len() == 5 * 1024 * 1024), "{route}");
    }
}

#[tokio::test]
async fn a_recording_past_its_routes_cap_is_answered_with_the_routes_code() {
    let cap = body_cap("POST", "/api/voice/transcribe?provider=openai-2");
    assert_eq!(cap.max, TRANSCRIBE_BODY_MAX);
    let whole = read_body(&mut sent(TRANSCRIBE_BODY_MAX), cap.max).await;
    assert!(matches!(&whole, Body::Whole(bytes) if bytes.len() == TRANSCRIBE_BODY_MAX));
    assert_eq!(read_body(&mut sent(TRANSCRIBE_BODY_MAX + 1), cap.max).await, Body::TooLarge);
    let (status, answer) = cap.too_large().expect("the route's own answer");
    assert_eq!((status, answer["error"].as_str()), (413, Some("too_long")));
    // Only that route and method.
    assert_eq!(body_cap("GET", "/api/voice/transcribe").max, MAX_BODY);
    assert_eq!(body_cap("POST", "/api/voice/providers").max, MAX_BODY);
}

/// A piece that would take a body past its cap is not added.
#[test]
fn a_piece_past_the_cap_is_not_added() {
    let mut body = vec![0; 90];
    assert!(!add(&mut body, &[1; 11], 100));
    assert_eq!(body.len(), 90);
    assert!(add(&mut body, &[1; 10], 100));
    assert_eq!(body.len(), 100);
}
