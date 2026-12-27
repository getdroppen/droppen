// Whether the hub takes join codes (`lib/hub/join-codes.ts`): asked with a
// token that is none, so nothing is made or spent; once, not again for a few
// minutes; and a hub that switched them off, one from before them and one
// that does not answer are told apart — what a page offers follows from it.
import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { ASK_AGAIN_MS, askJoinCodes, forgetJoinCodesAnswer, joinCodesOn, noteJoinCodes } from "../src/lib/hub/join-codes.js";
import { JoinHub } from "./fake-join-codes.js";

beforeEach(() => forgetJoinCodesAnswer());

test("a hub that takes them, one that switched them off, one from before them: signed in or not", async () => {
  for (const [mode, on] of [["on", true], ["off", false], ["absent", false]] as const) {
    const hub = new JoinHub();
    const computer = await hub.computer();
    hub.joins.mode = mode;
    await askJoinCodes(computer.api, `in-${mode}`, computer.session.token);
    await askJoinCodes(hub.api(), `out-${mode}`, null);
    assert.equal(joinCodesOn(`in-${mode}`), on, mode);
    assert.equal(joinCodesOn(`out-${mode}`), on, mode);
    assert.deepEqual(hub.joins.calls, [{ request: "POST /v1/join-codes", token: "" }, { request: "POST /v1/join-codes/look", token: "" }]);
    assert.deepEqual(hub.joins.codes, [], "nothing was made");
  }
});

test("asked once, however many parts of the page want to know, and not again for a few minutes — answered or not", async () => {
  const hub = new JoinHub();
  const api = hub.api();
  await Promise.all([askJoinCodes(api, "a", null, 0), askJoinCodes(api, "a", null, 0)]);
  await askJoinCodes(api, "a", null, ASK_AGAIN_MS - 1);
  assert.equal(hub.joins.calls.length, 1);
  await askJoinCodes(api, "a", null, ASK_AGAIN_MS);
  assert.equal(hub.joins.calls.length, 2);

  hub.joins.next.set("POST /v1/join-codes/look", "offline");
  await askJoinCodes(api, "b", null, 0);
  assert.equal(joinCodesOn("b"), null, "not known: no answer is not a no");
  await askJoinCodes(api, "b", null, ASK_AGAIN_MS - 1);
  assert.equal(hub.joins.calls.length, 3);
});

test("too many asks, or an e-mail not confirmed yet, is a hub that takes them; one not known to be asked says nothing", async () => {
  const hub = new JoinHub();
  const computer = await hub.computer();
  hub.joins.next.set("POST /v1/join-codes", { status: 429, body: { error: "rate_limited", message: "slow down" } });
  await askJoinCodes(computer.api, "often", computer.session.token);
  assert.equal(joinCodesOn("often"), true);
  hub.joins.next.set("POST /v1/join-codes", { status: 403, body: { error: "email_unverified", message: "confirm it" } });
  await askJoinCodes(computer.api, "unconfirmed", computer.session.token);
  assert.equal(joinCodesOn("unconfirmed"), true);
  assert.equal(joinCodesOn("never asked"), undefined);
});

test("what a code's own answer says holds from then on", async () => {
  const hub = new JoinHub();
  await askJoinCodes(hub.api(), "a", null);
  assert.equal(joinCodesOn("a"), true);
  noteJoinCodes("a", false);
  assert.equal(joinCodesOn("a"), false);
  await askJoinCodes(hub.api(), "a", null);
  assert.equal(joinCodesOn("a"), false);
  assert.equal(hub.joins.calls.length, 1);
});
