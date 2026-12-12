//! A request body the bridge takes in before it sends it on: up to its
//! route's cap, checked before each piece is added, and what is answered
//! past it.

use std::future::Future;

use droppen_proto::bridge::{Kind, MessageReader};
use droppen_proto::driver::{Stream, StreamEvent};

/// The largest rpc request body the bridge buffers, for a route without a
/// cap of its own.
pub(super) const MAX_BODY: usize = 64 * 1024 * 1024;

/// The transcription route's own body cap: a recording of at most 4 MiB and
/// 64 KiB of multipart framing, as the route takes
/// (`droppen_drive::voice::TRANSCRIBE_BODY_MAX`; a server test holds the two
/// equal).
pub const TRANSCRIBE_BODY_MAX: usize = 4 * 1024 * 1024 + 64 * 1024;

/// The routes whose body is held to a cap of its own, with the code and the
/// sentence the route itself answers past it.
const CAPPED: [(&str, &str, usize, &str, &str); 1] = [(
    "POST",
    "/api/voice/transcribe",
    TRANSCRIBE_BODY_MAX,
    "too_long",
    "the recording must be at most 120 seconds long",
)];

/// How much of a request's body the bridge takes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyCap {
    /// The most bytes taken in.
    pub max: usize,
    /// The route's own code and sentence for a body past [`Self::max`];
    /// `None`: past it, the stream is closed, as for a malformed request.
    route_answer: Option<(&'static str, &'static str)>,
}

impl BodyCap {
    /// The answer to a body past [`Self::max`], when the route has its own:
    /// `413` with the route's code and sentence (`hint`), as the route would
    /// answer on this computer.
    pub fn too_large(&self) -> Option<(u16, serde_json::Value)> {
        self.route_answer
            .map(|(code, hint)| (413, serde_json::json!({ "error": code, "hint": hint })))
    }
}

/// The cap on the body of a `method` request (in any case, as the route's
/// class is judged) to `path` (its query left off).
pub fn body_cap(method: &str, path: &str) -> BodyCap {
    let route = path.split(['?', '#']).next().unwrap_or_default();
    match CAPPED.iter().find(|(capped, at, ..)| capped.eq_ignore_ascii_case(method) && *at == route) {
        Some(&(_, _, max, code, hint)) => BodyCap {
            max,
            route_answer: Some((code, hint)),
        },
        None => BodyCap {
            max: MAX_BODY,
            route_answer: None,
        },
    }
}

/// What reading a request's body came to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Body {
    /// All of it, up to `End`.
    Whole(Vec<u8>),
    /// More than the cap: reading stopped short of it.
    TooLarge,
    /// A message that has no place in a body.
    Malformed,
    /// The stream ended first.
    Gone,
}

/// Where a body's messages come from: a stream, or a test's list of them.
pub(super) trait Events {
    /// The next thing that happened; `None` once it is gone.
    fn next_event(&mut self) -> impl Future<Output = Option<StreamEvent>> + Send;
}

impl Events for Stream {
    fn next_event(&mut self) -> impl Future<Output = Option<StreamEvent>> + Send {
        self.recv()
    }
}

/// The body of an rpc request off `events`, up to `End`, never more than
/// `max` bytes of it held: a message whose header says it would take the
/// body past `max` is refused then, not once it has all arrived.
pub(super) async fn read_body(events: &mut impl Events, max: usize) -> Body {
    let mut reader = MessageReader::new();
    let mut body = Vec::new();
    loop {
        match events.next_event().await {
            Some(StreamEvent::Data(data)) => {
                reader.push(&data);
                loop {
                    if let Some((Kind::Binary | Kind::Text, len)) = reader.pending() {
                        if body.len().saturating_add(len) > max {
                            return Body::TooLarge;
                        }
                    }
                    match reader.next_message() {
                        Ok(Some((Kind::End, _))) => return Body::Whole(body),
                        Ok(Some((Kind::Binary | Kind::Text, piece))) => {
                            if !add(&mut body, &piece, max) {
                                return Body::TooLarge;
                            }
                        }
                        Ok(Some((Kind::Head, _))) | Err(_) => return Body::Malformed,
                        Ok(None) => break,
                    }
                }
            }
            Some(StreamEvent::Closed(_)) | None => return Body::Gone,
        }
    }
}

/// Add `piece` to `body`, unless that takes it past `max`: checked before,
/// so a body never holds more than its cap.
pub(super) fn add(body: &mut Vec<u8>, piece: &[u8], max: usize) -> bool {
    if body.len() + piece.len() > max {
        return false;
    }
    body.extend_from_slice(piece);
    true
}
