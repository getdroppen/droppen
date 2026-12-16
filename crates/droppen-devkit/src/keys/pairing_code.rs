//! The new device's half of a numeric-code pairing ([`Device::pair_by_code`]),
//! and the [`Claim`] it may post after its answer that it takes another
//! device's place.

use std::time::Duration;

use droppen_proto::pairing::{channel_id, Answer, Claim, Hello};
use droppen_proto::pake::{Cpace, Role};
use rand::rngs::OsRng;
use serde_json::{json, Value};

use crate::{err, post, Device, Result};

impl Device {
    /// [`Device::pair_by_code`], and with `replaces` the [`Claim`] that this
    /// device takes that one's place, posted right after the answer.
    pub async fn pair_by_code_replacing(&mut self, code: &str, replaces: Option<&str>, timeout: Duration) -> Result<usize> {
        let v: Value = post(
            &self.http,
            &format!("{}/v1/pairings", self.hub.http),
            Some(&self.token),
            &json!({"device": self.id}),
        )
        .await?;
        let id = v["id"].as_str().ok_or("no pairing id")?.to_string();
        let hello = Hello::decode(&self.pairing_wait(&id, "initiator", timeout).await?).map_err(err("hello"))?;
        let ci = channel_id(&self.account, &self.id);
        let (run, share) = Cpace::start(Role::Responder, code.as_bytes(), &ci, &hello.sid, &mut OsRng).map_err(err("cpace"))?;
        let keys = run.finish(&hello.share).map_err(err("cpace"))?;
        let answer = Answer::new(&hello, share, &self.id, self.sign.verifying_key().to_bytes(), self.dh.public(), &keys);
        self.pairing_post(&id, "responder", &answer.encode()).await?;
        if let Some(replaces) = replaces {
            self.pairing_post(&id, "responder", &Claim::new(replaces, &keys.pair_secret).encode()).await?;
        }
        // One run per code: whatever comes next is not answered, and the
        // rendezvous goes once the delivery is in (or never came).
        let secret = *keys.pair_secret;
        let got = self.await_delivery(&secret, timeout).await;
        self.pairing_close(&id).await;
        got
    }
}
