//! What a turn proves about the user's own Claude login.

use droppen_accounts::quota::UsageLogin;
use droppen_accounts::rest;
use droppen_accounts::store::AccountKind;
use droppen_sessions::account::LimitClass;

use super::Driver;
use crate::quota::PROBE_SPAN;

impl Driver {
    /// The model answered a turn asked at `asked_at_ms`. If it ran on the user's
    /// own login, that login worked then: a refused-credential rest from before
    /// is over, and so is a probe's older verdict that nobody is signed in to it.
    ///
    /// A mark made since the turn was asked stays, because a long turn can end
    /// well after another session, or a probe, found the login gone. So does
    /// every mark when it is not known when the turn was asked. The next turn
    /// settles both.
    ///
    /// A stored credential's rest ends when the credential is replaced. This
    /// server never sees that happen to the user's own login: they sign in again
    /// or mend a key in `~/.claude/settings.json`, and the next turn goes
    /// through. A subscription's turn carries a quota reading, which ends the
    /// verdict too; a gateway's or an API key's never does.
    pub(super) async fn note_local_login_works(&self, asked_at_ms: Option<i64>) {
        let Some(asked_at_ms) = asked_at_ms else { return };
        let Some(login) = self.usage_login().await else { return };
        let host = &self.runs.host;
        let account_id = match &login {
            UsageLogin::Account(id) => {
                let account = host.accounts.get(id).await;
                if account.is_none_or(|account| account.kind != AccountKind::Local) {
                    return;
                }
                id.as_str()
            }
            UsageLogin::Local => rest::LOCAL_CLAUDE,
            UsageLogin::AgyLocal => return,
        };
        match host.accounts.limit_log().clear_class_before(account_id, LimitClass::Auth, asked_at_ms) {
            Ok(0) => {}
            Ok(_) => tracing::info!(
                account = %account_id,
                session = %self.id,
                "a turn went through on a login resting on a refused credential; the rest is over"
            ),
            Err(error) => tracing::warn!(account = %account_id, %error, "cannot end a refused-credential rest"),
        }
        // A verdict carries the time its probe started, and can be as much
        // younger than that as a probe takes.
        host.quota
            .clear_not_logged_in_before(&login, asked_at_ms.saturating_sub(PROBE_SPAN.as_millis() as i64));
    }
}
