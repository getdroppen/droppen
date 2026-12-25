//! The Droppen link in the local API (local-aggregator §3.5): signing this
//! computer in to Droppen from the local settings, and out again.
//!
//! | route | | who |
//! |---|---|---|
//! | `GET /api/cloud` | where this instance stands, nothing secret | any local user |
//! | `POST /api/cloud/link {hub?, aggregate?}` | open an attempt: a nonce, and the public keys the droppen.app popup checks | the cloud owner; anyone while there is none |
//! | `POST /api/cloud/link/finish {attempt, nonce, code, email?}` | hand over the popup's RH1 code; enroll in process (202) | the user who opened the attempt |
//! | `POST /api/cloud/link/return {attempt, sealed}` | the browser hand-off (§4.9): droppen.app's sealed reply, from the page at `/link/return`; enroll as `finish` does (202) | whoever holds the reply: no login (the system browser has none) — it opens only with the attempt's one-off key and state ([`link_handoff`]) |
//! | `POST /api/cloud/link/cancel {attempt}` | drop the attempt (and an enrollment it started that no device completed) | the same |
//! | `POST /api/cloud/aggregator {enabled}` | turn the aggregator off (deleting the other devices' keys) or on again | the owner |
//! | `POST /api/cloud/unlink {deleteCopies}` | disconnect this computer: stop the link, delete everything under `agent/` (and the copy on the hub) | the owner |
//! | `POST /api/cloud/re-enroll-fresh` | only once its identity key was replaced elsewhere (its own chain says so): archive the seed, forget the enrollment, make a fresh seed (`{fingerprint, state: "unenrolled"}`) | the owner |
//! | `PUT /api/cloud/access {user, remote}` | which local accounts may see other machines | the owner |
//! | `POST /api/cloud/claim` | "I added this device": become the owner of an ownerless link | whoever manages it |
//! | `GET /api/agg/ws` | the local gateway: other devices' copies (S1-7, [`gateway`]) | a local account that may see other devices ([`remote_viewer`]) |
//!
//! **The rules**, before anything else on every route:
//!
//! 1. A request bridged from Droppen (`cloud:<device>`) is refused, 403
//!    `not_from_cloud`: a device reaching this computer through the link may
//!    not change the link, nor use this computer to reach others.
//! 2. Local authentication must be on and the caller signed in — to a local
//!    account, or as this device's owner through `remote-hand-server open`
//!    while it has no user account ([`droppen_auth::LOCAL_OWNER`]) — or the
//!    mutating routes answer 409 `local_auth_required`: once linked, other
//!    machines are reachable from here, which must never be open to anybody
//!    who can reach the port. Every request without a session is refused
//!    before it gets here, so this is only ever reached with
//!    `auth.enabled = false`.
//! 3. The `/api/*` Origin check ([`droppen_http::origin`]) and the bearer token
//!    ([`droppen_auth`]) apply as everywhere; there are no cookies, so there
//!    is no CSRF surface, and the attempt's nonce is a second binding.
//!
//! **What this computer ever gets from Droppen**: an RH1 enrollment code (one
//! machine, ten minutes, useless without the machine's proof) — never a
//! password, a login session or a device session. The code arrives from the
//! popup through the opener page and `finish`, or sealed to the attempt's
//! one-off key through the browser and `return` (the desktop app's window has
//! no `window.opener`, nor has a browser that blocks the popup); it is never
//! logged here.
//!
//! The attempt lives in memory only (one at a time, 15 minutes). Who owns the
//! link, and which local accounts may see other machines, is
//! `<instance>/cloud.json` (0600).

use std::sync::{Arc, Mutex};

use gotcha::axum::http::StatusCode;
use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State};
use serde::{Deserialize, Serialize};

use droppen_agent::fingerprint::machine_fingerprint;
use droppen_agent::status::{AgentStatus, Standing};
use droppen_agent::aggregator::controller::AggregatorHost;
use droppen_auth::{MaybeIdentity, RETURN_ROUTE};
use droppen_http::error::ApiError;
use droppen_http::extract::ApiJson;
use droppen_instance::paths::Paths;

mod access;
pub mod control;
mod file;
pub mod gateway;
pub mod hub_web;
mod link;
pub mod link_handoff;

pub use access::remote_viewer;
pub use file::LinkFile;
pub use link::{post_cancel, post_finish, post_link, post_return, web_origin, ATTEMPT_TTL_MS, DEFAULT_HUB, DEFAULT_HUB_WEB};

use access::*;
use control::{Control, ControlError};
use hub_web::HubWebs;
use link::*;

/// The link's local state: the hub link itself, the attempt in flight, and
/// `cloud.json`. One per server, which the link's routes reach through
/// [`CloudState`].
pub struct Cloud {
    /// The hub link ([`control`]).
    pub control: Arc<Control>,
    paths: Paths,
    attempt: Mutex<Option<Attempt>>,
    /// How the last browser hand-off ended, for the page that waits on it.
    handoff_outcome: Mutex<Option<HandoffOutcome>>,
    /// `cloud.json` is read and written one request at a time.
    file: Mutex<()>,
    /// Bumped whenever `cloud.json` changes: the gateway's connections look
    /// again at who may see other devices.
    changed: tokio::sync::watch::Sender<u64>,
    /// Where a browser signs in to each hub ([`hub_web`]).
    pub hub_webs: HubWebs,
    #[cfg(test)]
    default_hub_override: Mutex<Option<String>>,
}

impl Cloud {
    /// The link's local state for one server.
    pub fn new(paths: Paths) -> Arc<Self> {
        Arc::new(Self {
            control: Control::new(paths.clone()),
            paths,
            attempt: Mutex::new(None),
            handoff_outcome: Mutex::new(None),
            file: Mutex::new(()),
            changed: tokio::sync::watch::channel(0).0,
            hub_webs: HubWebs::default(),
            #[cfg(test)]
            default_hub_override: Mutex::new(None),
        })
    }

    /// The default hub for this server (`DROPPEN_HUB_DEFAULT`, else [`DEFAULT_HUB`]).
    pub(super) fn default_hub(&self) -> Result<String, ApiError> {
        #[cfg(test)]
        {
            let override_hub = self.default_hub_override.lock().expect("default hub").clone();
            if let Some(hub) = override_hub {
                return resolve_hub(Some(&hub));
            }
        }
        resolve_hub(None)
    }

    #[cfg(test)]
    pub(crate) fn set_default_hub(&self, hub: Option<String>) {
        *self.default_hub_override.lock().expect("default hub") = hub;
    }

    /// Hear whenever `cloud.json` changes (remote access, the aggregator, a
    /// sign-in or a disconnection).
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The aggregator's switch, for the link to hand to its device role:
    /// this server's `cloud.json` ([`LinkFile::wants_aggregator`]).
    pub fn aggregator_switch(&self) -> Arc<dyn droppen_agent::aggregator::Switch> {
        Arc::new(LinkFile::of(&self.paths))
    }

    #[cfg(test)]
    pub(crate) fn paths(&self) -> &Paths {
        &self.paths
    }
}

impl Cloud {
    /// The whole aggregator directory goes — other devices' machine keys and
    /// copies with the legacy key (local-aggregator §4.5, §4.7): this
    /// computer leaves its account, or turns aggregation off.
    fn forget_aggregator(&self) -> Result<(), ApiError> {
        // What the gateway shows of them goes at once, with the files.
        self.control.live().clear();
        droppen_agent::aggregator::forget_all(&self.paths).map_err(ApiError::internal)
    }
}

/// `{error: code, message}` at `status`.
fn refusal(status: StatusCode, code: &str, message: &str) -> ApiError {
    ApiError::coded(status, code, message)
}

// ---------------------------------------------------------------- bodies

/// This computer's Droppen account, as far as it knows it.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CloudAccount {
    /// The account id (`a-…`).
    pub id: String,
    /// The account key's fingerprint, as `agent enroll` shows it.
    pub fingerprint: String,
    /// The account's e-mail address, as the droppen.app popup said it (display only).
    pub email: Option<String>,
}

/// This computer as a machine of the account.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CloudMachine {
    /// Its id in the account (`m-…`), once the hub assigned one.
    pub id: Option<String>,
    /// The host name it reports.
    pub hostname: String,
    /// Its keys' fingerprint: 8 groups of 4 hex digits, the same string the
    /// droppen.app consent page shows.
    pub fingerprint: Option<String>,
}

/// The hub connection.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CloudLinkHealth {
    /// The link runs in this server.
    pub running: bool,
    /// Signed in to the hub now.
    pub connected: bool,
    /// Since when (ms) it has been connected, or not.
    pub since_ms: Option<u64>,
    /// Why the connection last failed.
    pub error: Option<String>,
    /// The hub refuses this computer's sign-in: retried, and never taken as
    /// a removal (only the verified chain removes it).
    pub refused: Option<String>,
    /// Machine-readable refusal code when `refused` is set (e.g. `"clock_skew"`).
    pub refusal_code: Option<String>,
    /// Estimated local clock offset from the hub in ms (`local_ms - server_time_ms`),
    /// set when sign-in was refused for `clock_skew`.
    pub clock_skew_ms: Option<i64>,
    /// The hub's reported Unix epoch clock in ms, set when sign-in was refused for `clock_skew`.
    pub server_time_ms: Option<u64>,
    /// Estimated local clock offset from a relay in ms (`local_ms - server_time_ms`),
    /// set when a relay refuses sign-in for `clock_skew` while the hub is connected.
    pub relay_clock_skew_ms: Option<i64>,
    /// The relay's reported Unix epoch clock in ms, set alongside `relay_clock_skew_ms`.
    pub relay_server_time_ms: Option<u64>,
    /// The verified device chain's seq.
    pub chain_seq: Option<u64>,
    /// Current devices and machines in the account.
    pub devices: Option<u64>,
    /// Current machines in the account.
    pub machines: Option<u64>,
    /// When this machine learnt it was removed.
    pub removed_ms: Option<u64>,
    /// Chain conflicts this machine saw.
    pub alarms: Vec<String>,
    /// Account changes this machine saw (newest last).
    pub changes: Vec<String>,
    /// Renewing this computer's identity key.
    pub rotation: CloudRotation,
}

/// Renewing this computer's identity key (`docs/host-identity-rotation.md`
/// §3.5, §3.7): what the local settings show.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CloudRotation {
    /// `idle`; `staged` (a new key waits for the renewal to be written);
    /// `renewed` (it took a renewed key within the last day); `refused` (the
    /// hub refuses its key as renewed but showed no renewal: it retries,
    /// nothing else changes); `foreign` (its identity key was replaced
    /// elsewhere — its own chain gives its id keys it does not hold, for
    /// example after restoring a backup made before a renewal: the link
    /// stopped; `POST /api/cloud/re-enroll-fresh` adds it again under a new
    /// identity); `unreadable` (renewed, and a staged key it may have been
    /// renewed to does not read: the link stopped until the file beside its
    /// key is put right — never taken for `foreign`).
    pub state: String,
    /// For a renewal confirmed on this computer: the code to type on the
    /// admin device (`XXXX-XXXX`), for ten minutes.
    pub code: Option<String>,
    /// Until when (ms) the code is shown.
    pub code_expires_ms: Option<u64>,
    /// When (ms) it took the renewed key.
    pub renewed_ms: Option<u64>,
    /// Its fingerprint before (8 groups of 4 hex digits).
    pub previous_fingerprint: Option<String>,
    /// Why: `renewed_elsewhere` for `foreign`, `rotated` for `refused`,
    /// `staged_key_unreadable` for `unreadable`.
    pub reason: Option<String>,
}

impl From<droppen_agent::rotation::Status> for CloudRotation {
    fn from(s: droppen_agent::rotation::Status) -> Self {
        Self {
            state: s.state,
            code: s.code,
            code_expires_ms: s.code_expires_ms,
            renewed_ms: s.renewed_ms,
            previous_fingerprint: s.previous_fingerprint,
            reason: s.reason,
        }
    }
}

/// The aggregator: this computer controlling the account's other devices
/// with its one identity (local-aggregator §5, S1-4).
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CloudAggregator {
    /// Whether the owner wants it.
    pub enabled: bool,
    /// `on` (it runs: the link runs and the chain names this computer),
    /// `off`, or `pending` (a key an older release prepared for a sign-in).
    pub state: String,
    /// Signed in to the hub as a device now.
    pub signed_in: bool,
    /// Why its last round failed.
    pub error: Option<String>,
    /// The devices that accept this computer's control, and the keys held of each.
    pub hosts: Vec<AggregatorHost>,
    /// When it last asked the account's admins for keys it lacks.
    pub asked_ms: Option<u64>,
}

/// The sign-in in flight.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CloudAttempt {
    /// Its id.
    pub id: String,
    /// When it expires (ms).
    pub expires_ms: u64,
    /// Whether the caller opened it (only they can finish it).
    pub mine: bool,
    /// The droppen.app address that answers it through the browser (§4.9),
    /// for the caller who opened it only (it carries the attempt's state).
    pub handoff_url: Option<String>,
}

/// How the caller's last browser hand-off ended (§4.9): droppen.app's reply
/// came back through `/link/return`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CloudHandoff {
    /// The attempt it answered.
    pub attempt: String,
    /// `receiving` (taken: enrolling now), `handed_over` (the hub took the
    /// enrollment: a device of the account completes it) or `failed`.
    pub outcome: String,
    /// The machine id the hub assigned.
    pub machine: Option<String>,
    /// Why it failed: the error code (`hub_unreachable`, `refused`, …).
    pub error: Option<String>,
    /// Why it failed, in words.
    pub message: Option<String>,
    /// When (ms).
    pub at_ms: u64,
}

/// A local account, and whether it may see the other devices here (S1-7).
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct LocalAccountAccess {
    /// The local account.
    pub user: String,
    /// Whether it sees the other devices here now.
    pub remote: bool,
    /// Whether it is the owner (it signed this device in, or claimed it):
    /// it always sees them, and decides who else does.
    pub owner: bool,
}

/// One local account's access to other machines.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct RemoteAccess {
    /// The local account.
    pub user: String,
    /// Whether it may see and use other machines.
    pub remote: bool,
}

/// `GET /api/cloud`: where this computer stands with Droppen. Nothing secret.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CloudStatus {
    /// `none` (never signed in), `enrolling` (waiting for a device to add
    /// it), `linked`, `not_hosting` (still in the account, but not running
    /// AI in it: no streams, no channels, until a device makes it run AI
    /// again), `removed` (the account removed it) or `broken` (its state
    /// does not load).
    pub state: String,
    /// Whether local authentication is on (signing in needs it).
    pub local_auth: bool,
    /// The hub, as the agent signs in to it (`wss://…`).
    pub hub: String,
    /// Where a browser signs in to the hub, which the sign-in popup and the
    /// browser hand-off open: the app origin the hub's
    /// `/.well-known/droppen-hub` names (`https://my.droppen.app`), else the
    /// hub's own origin as `https://`.
    pub hub_web: String,
    /// The account, once known.
    pub account: Option<CloudAccount>,
    /// This computer as a machine.
    pub machine: CloudMachine,
    /// The hub connection, once there is a state.
    pub link: Option<CloudLinkHealth>,
    /// The aggregator.
    pub aggregator: CloudAggregator,
    /// The sign-in in flight.
    pub attempt: Option<CloudAttempt>,
    /// How the caller's last browser hand-off ended (kept for as long as an
    /// attempt lives).
    pub handoff: Option<CloudHandoff>,
    /// The local account that signed this computer in.
    pub owner: Option<String>,
    /// Whether the caller may manage the link.
    pub can_manage: bool,
    /// Which local accounts may see other machines.
    pub remote_access: Vec<RemoteAccess>,
    /// Whether the caller sees the other devices here (the local gateway,
    /// S1-7): who manages the link, or a local account it let see them;
    /// nobody while local authentication is off.
    pub sees_other_devices: bool,
    /// Every local account and whether it sees the other devices here — for
    /// whoever manages the link only (empty for anyone else).
    pub accounts: Vec<LocalAccountAccess>,
    /// Nobody owns this device's link (it was enrolled from the command line,
    /// or its owner's local account is gone), so nobody sees the other
    /// devices here; the caller manages the link and may claim it
    /// (`POST /api/cloud/claim`).
    pub can_claim: bool,
}

/// `POST /api/cloud/link`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct LinkRequest {
    /// Another hub than the default (advanced).
    pub hub: Option<String>,
    /// Also run this computer as an aggregator (default `true`).
    pub aggregate: Option<bool>,
}

/// An already-enrolled computer's place, for the popup's "only add the
/// aggregator" variant.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct LinkEnrolled {
    /// The account key's fingerprint, 32 hex digits.
    pub account_fp: String,
    /// The machine id.
    pub id: String,
}

/// The machine's keys for the popup to check the enrollment proof against.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct LinkMachine {
    /// The host name (for reference only).
    pub hostname: String,
    /// Ed25519, 64 hex digits.
    pub sign_key: String,
    /// X25519, 64 hex digits.
    pub dh_key: String,
    /// The keys' fingerprint.
    pub fingerprint: String,
    /// Set when this computer is enrolled already.
    pub enrolled: Option<LinkEnrolled>,
}

/// The aggregator's pending keys.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct LinkAggregator {
    /// Ed25519, 64 hex digits.
    pub sign_key: String,
    /// X25519, 64 hex digits.
    pub dh_key: String,
}

/// An attempt: what the opener page hands the popup.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct LinkAttempt {
    /// The attempt's id.
    pub attempt: String,
    /// The nonce the popup's messages must carry (32 hex digits). Only ever
    /// between this page and the popup — never in a URL.
    pub nonce: String,
    /// The popup's origin, where the browser signs in: the hub's app origin
    /// (`https://my.droppen.app`), else its own (`https://droppen.app`).
    pub hub_web: String,
    /// When the attempt expires (ms).
    pub expires_ms: u64,
    /// This computer as a machine.
    pub machine: LinkMachine,
    /// The aggregator's pending keys (when aggregation was asked for).
    pub aggregator: Option<LinkAggregator>,
    /// The droppen.app address that answers this attempt through the browser
    /// instead of the popup (§4.9: the desktop app's window, a blocked popup):
    /// `<hub>/link#droppen-link=…`. It carries the attempt's state in its
    /// fragment — never in a query, never logged. `null` when the request
    /// said no `Origin` to come back to.
    pub handoff_url: Option<String>,
}

/// `POST /api/cloud/link/finish`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct FinishRequest {
    /// The attempt's id.
    pub attempt: String,
    /// Its nonce.
    pub nonce: String,
    /// The popup's RH1 enrollment code.
    pub code: String,
    /// The account's e-mail address, as the popup said it (display only).
    pub email: Option<String>,
}

/// `POST /api/cloud/link/return`: droppen.app's sealed reply, as the page at
/// `/link/return` took it from its address.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ReturnRequest {
    /// The attempt's id.
    pub attempt: String,
    /// The sealed reply, base64url.
    pub sealed: String,
}

/// The enrollment the hub took (202: a device completes it).
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct FinishResult {
    /// The machine id the hub assigned.
    pub machine: String,
    /// The account.
    pub account: String,
}

/// `POST /api/cloud/link/cancel`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CancelRequest {
    /// The attempt's id.
    pub attempt: String,
}

/// `POST /api/cloud/aggregator`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AggregatorRequest {
    /// `false` turns it off and deletes the other devices' keys here; `true`
    /// turns it on again (chain v3 needs nothing from droppen.app for it: this
    /// computer controls with the identity it already has).
    pub enabled: bool,
}

/// `POST /api/cloud/unlink`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct UnlinkRequest {
    /// Also delete this machine's encrypted copy on the hub.
    pub delete_copies: Option<bool>,
}

/// `POST /api/cloud/re-enroll-fresh`: this computer's new identity.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ReEnrollFresh {
    /// The new identity key's fingerprint (8 groups of 4 hex digits).
    pub fingerprint: String,
    /// `unenrolled`: it waits for a registration code.
    pub state: String,
}

/// `PUT /api/cloud/access`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AccessRequest {
    /// The local account.
    pub user: String,
    /// Whether it may see and use other machines.
    pub remote: bool,
}

// ---------------------------------------------------------------- handlers

fn standing_name(state: Standing) -> &'static str {
    match state {
        Standing::None => "none",
        Standing::Enrolling => "enrolling",
        Standing::Linked => "linked",
        Standing::NotHosting => "not_hosting",
        Standing::Removed => "removed",
        Standing::Broken => "broken",
    }
}

/// The status for `user` (`None`: nobody signed in, local authentication off).
async fn status_for(state: &CloudState, user: Option<&str>) -> CloudStatus {
    let cloud = &state.cloud;
    let agent: AgentStatus = cloud.control.status();
    // Read once: the lenient view (for what the status shows of the owner)
    // and the strict one (for who may see other devices) are the same read.
    let strict = cloud.read_file_strict();
    let file = strict.clone().unwrap_or_default();
    let attempt = cloud.live_attempt();
    // Signed in with authentication on: nobody without a session gets here.
    let local_auth = !state.auth.is_off() && user.is_some();
    let owner_now = match user {
        Some(user) => local_owner_now(state, user).await,
        None => false,
    };
    let can_manage = match user {
        Some(user) => local_auth && may_manage(state, &file, user).await,
        None => false,
    };
    // What is copied of the other devices is theirs (§4.6; the user's
    // decision of 2026-10-19): shown to the owner, and to the local accounts
    // the owner allowed — never while there is no owner (or its account is
    // gone, or `cloud.json` does not read), never with local authentication off.
    let created = self::accounts(state).await;
    let owner = strict.as_ref().and_then(|f| owner_of(f, &created));
    let sees_other_devices = if owner_now {
        strict.is_some()
    } else {
        sees_other_devices(strict.as_ref(), &created, local_auth, user)
    };
    // Whoever manages an ownerless link may say "I added this device" — a
    // local account; the local owner already is the owner while it lasts.
    let can_claim = can_manage && !owner_now && strict.is_some() && owner.is_none() && !matches!(agent.state, Standing::None);
    let accounts = if can_manage {
        created
            .keys()
            .map(|name| LocalAccountAccess {
                remote: self::sees_other_devices(strict.as_ref(), &created, local_auth, Some(name)),
                owner: owner == Some(name.as_str()),
                user: name.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };
    let (hub, hub_web) = match (&agent.hub, &attempt) {
        (Some(hub), Some(a)) if a.hub == *hub => (hub.clone(), a.hub_web.clone()),
        (Some(hub), _) => {
            let hub_web = cloud.hub_webs.for_status(hub).await;
            (hub.clone(), hub_web)
        }
        (None, Some(a)) => (a.hub.clone(), a.hub_web.clone()),
        (None, None) => {
            // Without an account or an in-flight sign-in, never contact the hub:
            // report the known browser origin until `POST /api/cloud/link` asks.
            let hub = cloud.default_hub().unwrap_or_else(|_| "wss://api.droppen.app".into());
            let hub_web = known_web_origin(&hub);
            (hub, hub_web)
        }
    };
    // The fingerprint only when the key exists already: a status is never
    // what makes one.
    let fingerprint = droppen_agent::AgentFiles::of(&cloud.paths)
        .has_machine_key()
        .then(|| cloud.control.identity().ok())
        .flatten()
        .map(|identity| machine_fingerprint(&identity));
    let has_state = !matches!(agent.state, Standing::None);
    CloudStatus {
        state: standing_name(agent.state).into(),
        local_auth,
        hub,
        hub_web,
        account: agent.account.clone().map(|id| CloudAccount {
            id,
            fingerprint: agent.account_fingerprint.clone().unwrap_or_default(),
            email: file.email.clone(),
        }),
        machine: CloudMachine {
            id: agent.machine.clone(),
            hostname: droppen_http::hostname(),
            fingerprint,
        },
        link: has_state.then(|| CloudLinkHealth {
            running: agent.running,
            connected: agent.connected,
            since_ms: agent.since_ms,
            error: agent.error.clone(),
            refused: agent.refused.clone(),
            refusal_code: agent.refusal_code.clone(),
            clock_skew_ms: agent.clock_skew_ms,
            server_time_ms: agent.server_time_ms,
            relay_clock_skew_ms: agent.relay_clock_skew_ms,
            relay_server_time_ms: agent.relay_server_time_ms,
            chain_seq: agent.chain_seq,
            devices: agent.devices.map(|n| n as u64),
            machines: agent.machines.map(|n| n as u64),
            removed_ms: agent.removed_ms,
            alarms: agent.alarms.iter().map(|a| a.what.clone()).collect(),
            changes: agent.changes.iter().map(|a| a.what.clone()).collect(),
            rotation: agent.rotation.clone().into(),
        }),
        aggregator: {
            let control = cloud.control.control_status().filter(|c| c.running);
            CloudAggregator {
                enabled: LinkFile::of(&cloud.paths).wants_aggregator(),
                state: if droppen_agent::aggregator::key_path(&cloud.paths).exists() {
                    "pending".into()
                } else if control.is_some() {
                    "on".into()
                } else {
                    "off".into()
                },
                signed_in: control.as_ref().is_some_and(|c| c.signed_in),
                error: control.as_ref().and_then(|c| c.error.clone()),
                hosts: {
                    let mut hosts = control.as_ref().map(|c| c.hosts.clone()).unwrap_or_default();
                    if !sees_other_devices {
                        for host in &mut hosts {
                            host.copy = None;
                        }
                    }
                    hosts
                },
                asked_ms: control.as_ref().and_then(|c| c.asked_ms),
            }
        },
        attempt: attempt.map(|a| {
            let mine = user == Some(a.owner.as_str());
            CloudAttempt {
                mine,
                handoff_url: a.handoff.as_ref().filter(|_| mine).map(|h| h.url().to_string()),
                id: a.id,
                expires_ms: a.expires_ms,
            }
        }),
        handoff: cloud.handoff_outcome_for(user),
        owner: file.owner.clone(),
        can_manage,
        remote_access: file
            .remote_access
            .iter()
            .map(|(user, remote)| RemoteAccess {
                user: user.clone(),
                remote: *remote,
            })
            .collect(),
        sees_other_devices,
        accounts,
        can_claim,
    }
}

/// What the link's routes and the gateway use of the server's state.
#[derive(Clone)]
pub struct CloudState {
    /// The hub link, the attempt in flight and `cloud.json`.
    pub cloud: Arc<Cloud>,
    /// Local accounts and logins: who may manage the link, and who may view
    /// the copies.
    pub auth: Arc<droppen_auth::Auth>,
    /// Whether the Droppen desktop app runs this server.
    pub desktop_app: bool,
    /// Cancelled by the shutdown supervisor; the gateway's sockets close on it.
    pub cancel: tokio_util::sync::CancellationToken,
}
droppen_http::substate!(CloudState);

/// Where this computer stands with Droppen.
#[api(
    id = "cloud_status",
    group = "cloud",
    summary = "Droppen link status",
    responses(200 = "Where this computer stands with Droppen"),
    errors(403 = "Bridged from Droppen (`not_from_cloud`)")
)]
pub async fn get_cloud(State(state): State<CloudState>, #[api(skip)] who: MaybeIdentity) -> Result<Json<CloudStatus>, ApiError> {
    let user = caller(&who)?;
    Ok(Json(status_for(&state, user.as_deref()).await))
}

/// Turn the aggregator off — the other devices' keys here are deleted — or
/// on again (S1-4: it needs nothing from droppen.app since chain v3).
#[api(id = "cloud_aggregator", group = "cloud", summary = "Turn the aggregator off or on", responses(200 = "The status after"))]
pub async fn post_aggregator(
    State(state): State<CloudState>,
    #[api(skip)] who: MaybeIdentity,
    ApiJson(body): ApiJson<AggregatorRequest>,
) -> Result<Json<CloudStatus>, ApiError> {
    let user = local_user(&state, &who).await?;
    require_manager(&state, &user).await?;
    let cloud = &state.cloud;
    if body.enabled {
        cloud.update_file(|file| {
            file.aggregate = true;
            file.aggregator_off = false;
        })?;
        // The controller sees it on its next round; a chain change wakes it sooner.
        return Ok(Json(status_for(&state, Some(&user)).await));
    }
    // Off first (the controller stores nothing once it reads that), then
    // the directory, under the lock it stores under.
    cloud.update_file(|file| {
        file.aggregate = false;
        file.aggregator_off = true;
    })?;
    cloud.forget_aggregator()?;
    Ok(Json(status_for(&state, Some(&user)).await))
}

/// Disconnect this computer from Droppen.
#[api(
    id = "cloud_unlink",
    group = "cloud",
    summary = "Disconnect this computer from Droppen",
    responses(200 = "The status after"),
    errors(502 = "The copy on the hub could not be deleted (`hub_unreachable`)")
)]
pub async fn post_unlink(
    State(state): State<CloudState>,
    #[api(skip)] who: MaybeIdentity,
    ApiJson(body): ApiJson<UnlinkRequest>,
) -> Result<Json<CloudStatus>, ApiError> {
    let user = local_user(&state, &who).await?;
    require_manager(&state, &user).await?;
    let cloud = &state.cloud;
    if body.delete_copies.unwrap_or(false) {
        match cloud.control.delete_copies().await {
            Ok(n) => tracing::info!(n, "deleted the copy on the hub before disconnecting"),
            Err(ControlError::Unreachable(message)) => {
                // Nothing was disconnected: the link starts again, and the
                // owner can retry, or disconnect without deleting.
                cloud.control.start_if_enrolled().await;
                return Err(refusal(StatusCode::BAD_GATEWAY, "hub_unreachable", &message));
            }
            Err(error) => {
                cloud.control.start_if_enrolled().await;
                return Err(ApiError::internal(error.to_string()));
            }
        }
    }
    cloud.control.unenroll().await.map_err(|e| ApiError::internal(e.to_string()))?;
    *cloud.attempt.lock().expect("attempt") = None;
    cloud.forget_aggregator()?;
    cloud.delete_file()?;
    tracing::info!(by = %user, "disconnected this computer from Droppen");
    Ok(Json(status_for(&state, Some(&user)).await))
}

/// "Add this device again with a new identity" (`docs/host-identity-rotation.md`
/// §3.8 「只剩退役钥时」): only while this computer's identity key was replaced
/// elsewhere — its own verified chain gives its id keys it does not hold, for
/// example after restoring a backup made before a renewal
/// (`link.rotation.state` `foreign`; 409 `not_renewed_elsewhere` otherwise):
/// it holds only a retired key, which nothing renews in place.
/// Its seed is archived (`agent/machine-key.retired-<ms>.json`, never used
/// again), the old enrollment forgotten as a disconnection forgets it, and a
/// fresh seed made: the computer is signed in to Droppen again like a new
/// one, with a registration code, under a new id.
#[api(
    id = "cloud_re_enroll_fresh",
    group = "cloud",
    summary = "Add this computer again with a new identity",
    responses(200 = "The new identity's fingerprint; the computer waits for a registration code"),
    errors(409 = "Local authentication is off, or this computer's identity key was not replaced elsewhere (`not_renewed_elsewhere`)")
)]
pub async fn post_re_enroll_fresh(State(state): State<CloudState>, #[api(skip)] who: MaybeIdentity) -> Result<Json<ReEnrollFresh>, ApiError> {
    let user = local_user(&state, &who).await?;
    require_manager(&state, &user).await?;
    let cloud = &state.cloud;
    if cloud.control.status().rotation.state != "foreign" {
        return Err(refusal(
            StatusCode::CONFLICT,
            "not_renewed_elsewhere",
            "this computer's identity key was not replaced elsewhere: renew it from an admin device, or disconnect it",
        ));
    }
    let identity = cloud.control.re_enroll_fresh().await.map_err(|e| ApiError::internal(e.to_string()))?;
    *cloud.attempt.lock().expect("attempt") = None;
    cloud.forget_aggregator()?;
    cloud.delete_file()?;
    tracing::warn!(by = %user, "this computer starts again under a new identity; its old identity key was replaced elsewhere");
    Ok(Json(ReEnrollFresh {
        fingerprint: machine_fingerprint(&identity),
        state: "unenrolled".into(),
    }))
}

/// "I added this device": the caller becomes the owner of an ownerless link
/// (enrolled from the command line, or its owner's local account is gone) —
/// and so, alone at first, sees the other devices here (the user's decision
/// of 2026-10-19). Only whoever manages the link may; a link with an owner
/// here is refused (409 `has_owner`, decided under the file's lock: of two
/// claims at once, one wins), as is a `cloud.json` that does not read (409
/// `unreadable`: claiming must not write over the owner's settings). What
/// was allowed before goes: who else sees them is the new owner's to say.
#[api(
    id = "cloud_claim",
    group = "cloud",
    summary = "Claim this device's Droppen link",
    responses(200 = "The status after: the caller owns the link"),
    errors(
        403 = "Does not manage the link, or bridged from Droppen",
        409 = "Local authentication is off, the link has an owner here (`has_owner`), it is not signed in, or its settings do not read"
    )
)]
pub async fn post_claim(State(state): State<CloudState>, #[api(skip)] who: MaybeIdentity) -> Result<Json<CloudStatus>, ApiError> {
    let user = local_user(&state, &who).await?;
    require_manager(&state, &user).await?;
    if matches!(state.cloud.control.status().state, Standing::None) {
        return Err(refusal(StatusCode::CONFLICT, "not_linked", "this device is not signed in to Droppen"));
    }
    let accounts = accounts(&state).await;
    let Some(since) = accounts.get(&user).cloned() else {
        return Err(refusal(StatusCode::UNAUTHORIZED, "unauthorized", "this local account is gone"));
    };
    state.cloud.try_update_file(|f| {
        if owner_of(f, &accounts).is_some() {
            return Err(refusal(
                StatusCode::CONFLICT,
                "has_owner",
                "a local account here already owns this device's Droppen link",
            ));
        }
        f.owner = Some(user.clone());
        f.remote_access.clear();
        f.accounts_since.clear();
        f.accounts_since.insert(user.clone(), since);
        Ok(())
    })?;
    tracing::info!(owner = %user, "a local account claimed this device's Droppen link");
    Ok(Json(status_for(&state, Some(&user)).await))
}

/// Which local accounts may see and use other machines.
#[api(
    id = "cloud_access",
    group = "cloud",
    summary = "Set a local account's access to other machines",
    responses(200 = "The status after"),
    errors(
        403 = "Not the owner of the link (`not_owner`), or bridged from Droppen",
        404 = "No such local account (`no_user`)",
        409 = "Local authentication is off, or the link's settings do not read (`unreadable`)"
    )
)]
pub async fn put_access(
    State(state): State<CloudState>,
    #[api(skip)] who: MaybeIdentity,
    ApiJson(body): ApiJson<AccessRequest>,
) -> Result<Json<CloudStatus>, ApiError> {
    let user = local_user(&state, &who).await?;
    let accounts = accounts(&state).await;
    let Some(since) = accounts.get(&body.user).cloned() else {
        return Err(refusal(StatusCode::NOT_FOUND, "no_user", "no such local account"));
    };
    // The desktop app's own login is not somebody to let see other devices.
    if body.remote && state.auth.users.is_app(&body.user).await {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            "app_account",
            "the Droppen app's own account cannot be let see other devices",
        ));
    }
    // Only the owner says who else sees them — not anybody who may manage an
    // ownerless link (an allowance written then would hold for whoever
    // claims it later). Decided under the file's lock.
    state.cloud.try_update_file(|file| {
        if owner_of(file, &accounts) != Some(user.as_str()) {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                "not_owner",
                "only the local account that owns this device's Droppen link can say who else sees your other devices here",
            ));
        }
        file.remote_access.insert(body.user.clone(), body.remote);
        if body.remote {
            file.accounts_since.insert(body.user.clone(), since);
        } else if file.owner.as_deref() != Some(body.user.as_str()) {
            file.accounts_since.remove(&body.user);
        }
        Ok(())
    })?;
    Ok(Json(status_for(&state, Some(&user)).await))
}

impl CloudState {
    /// Register this module's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        CloudState: FromRef<S>,
    {
        router
            .get("/api/cloud", get_cloud)
            .post("/api/cloud/link", post_link)
            .post("/api/cloud/link/finish", post_finish)
            .post(RETURN_ROUTE, post_return)
            .post("/api/cloud/link/cancel", post_cancel)
            .post("/api/cloud/aggregator", post_aggregator)
            .post("/api/cloud/unlink", post_unlink)
            .post("/api/cloud/re-enroll-fresh", post_re_enroll_fresh)
            .put("/api/cloud/access", put_access)
            .post("/api/cloud/claim", post_claim)
    }
    #[cfg(test)]
    pub(crate) async fn status_for(&self, user: Option<&str>) -> CloudStatus {
        status_for(self, user).await
    }

    #[cfg(test)]
    pub(crate) async fn may_manage(&self, file: &file::CloudFile, user: &str) -> bool {
        access::may_manage(self, file, user).await
    }

    #[cfg(test)]
    pub(crate) async fn accounts(&self) -> std::collections::BTreeMap<String, String> {
        access::accounts(self).await
    }
}

#[cfg(test)]
mod tests;
