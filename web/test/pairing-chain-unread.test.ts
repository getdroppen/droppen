// A pairing delivery is acknowledged only for what was found of the delivery
// itself (`PairingResponder.checkMail`, `lib/hub/pairing.ts`): one that does
// not verify is taken out of the mailbox, as before, but a chain that could
// not be read to verify it against (offline, the hub unwell) says nothing of
// it — it stays for the next round, which pairs once the chain comes.
import assert from "node:assert/strict";
import test from "node:test";
import { offerFromText } from "../src/lib/e2e/index.js";
import { MAIL_PAIRING } from "../src/lib/hub/api.js";
import { candidateFromOffer, completePairing, PairingResponder, type ResponderState } from "../src/lib/hub/pairing.js";
import { createV2Genesis, FakeKeysHub } from "./fake-keys-hub.js";

const made: PairingResponder[] = [];
test.afterEach(() => {
  for (const r of made.splice(0)) r.stop();
});

/** Until `check` holds (or 3 s pass). */
async function until(check: () => boolean): Promise<void> {
  const end = Date.now() + 3_000;
  while (!check() && Date.now() < end) await new Promise((resolve) => setTimeout(resolve, 2));
}

test("a chain the pairing could not read leaves the delivery in the mailbox, and the next round pairs with it", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  const b = await hub.device("tok");
  assert.equal(b.standing, "absent");
  // The first read of the chain fails as a moment offline does; the next ones come.
  let reads = 0;
  const acked: { id: unknown; afterReads: number }[] = [];
  const api = Object.create(b.api) as typeof b.api;
  api.ackMail = (token, id) => {
    acked.push({ id, afterReads: reads });
    return b.api.ackMail(token, id);
  };
  const r = new PairingResponder({
    api,
    token: b.session.token,
    account: b.account,
    device: b.deviceId,
    signPublic: b.keys.signPublic,
    noise: b.noiseKeys,
    chain: async () => {
      if (++reads === 1) throw new TypeError("Failed to fetch");
      await b.sync();
      return b.chain;
    },
    storeUserKeys: (keys) => b.storeUserKeys(keys),
    pollMs: 1,
    chainRetries: 1,
  });
  made.push(r);
  const states: ResponderState["kind"][] = [];
  r.onState((s) => void states.push(s.kind));
  const text = await r.startOffer();
  assert.ok(offerFromText(text));
  await completePairing(
    {
      api: a.api,
      token: a.session.token,
      device: a.deviceId,
      signPublic: a.keys.signPublic,
      noise: a.noiseKeys,
      chain: () => a.chain!,
      append: (action) => a.append(action),
      withUserKeys: (use) => a.withUserKeys(use),
    },
    await candidateFromOffer(text, a.chain!),
  );
  const delivery = hub.mail.find((m) => m.recipient === b.deviceId && m.purpose === MAIL_PAIRING);
  assert.ok(delivery, "the delivery waits in the mailbox");
  await until(() => r.state.kind === "paired" || r.state.kind === "failed");
  assert.equal(states.includes("failed"), false, "never failed: a bad delivery it was not");
  assert.ok(reads >= 2, "the chain was read again");
  assert.deepEqual(r.state, { kind: "paired", epochs: [0] });
  assert.deepEqual(
    acked.filter((x) => String(x.id) === String(delivery.id)).map((x) => x.afterReads > 1),
    [true],
    "acknowledged once, after the chain it was checked against came",
  );
  assert.deepEqual(await b.vault.epochs(), [0], "and its keys kept");
});
