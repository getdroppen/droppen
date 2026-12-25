//! What a turn proves about the user's own Claude login.

use droppen_accounts::quota::UsageLogin;
use droppen_accounts::rest;
use droppen_accounts::store::AccountKind;

use super::Driver;

impl Driver {
    /// The model answered a turn. If it ran on the user's own login, that login
    /// works: a refused-credential rest on it is over, and so is a probe's
    /// verdict that nobody is signed in to it.
    ///
    /// A stored credential's rest ends when the credential is replaced. This
    /// server never sees that happen to the user's own login: they sign in again
    /// or mend a key in `~/.claude/settings.json`, and the next turn goes
    /// through. A subscription's turn carries a quota reading, which ends the
    /// verdict too; a gateway's or an API key's never does.
    pub(super) async fn note_local_login_works(&self) {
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
        host.credential_accepted(account_id, &self.id);
        if host.quota.is_unhealed_not_logged_in(&login) {
            host.quota.clear_probe_error(&login);
        }
    }
}
