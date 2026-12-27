//! JSON request and response bodies for the `/api/cloud` routes: the status
//! snapshot ([`CloudStatus`] and its nested types), the sign-in attempt and
//! hand-off payloads, and the aggregator, unlink, re-enroll, and access bodies.

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_agent::aggregator::controller::AggregatorHost;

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
    /// browser hand-off open: when not in an active account membership and no
    /// sign-in is in flight, the known app origin (`https://my.droppen.app`)
    /// for the default hub or the hub's own origin without contacting any hub
    /// (while `removed`, `hub` stays the hub it was on and `hub_web` is the
    /// default hub's, where signing in again starts); during sign-in or while
    /// enrolled, the app origin the hub's `/.well-known/droppen-hub` names,
    /// falling back to that same known origin.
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
    /// The popup's origin, where the browser signs in: the app origin the hub's
    /// `/.well-known/droppen-hub` names (`https://my.droppen.app`), falling
    /// back to `https://my.droppen.app` for the default hub or the hub's own
    /// origin otherwise.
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
