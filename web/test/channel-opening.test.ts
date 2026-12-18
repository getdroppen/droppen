// A channel being opened on a carrier (`lib/hub/machine-helpers.ts`), until a
// driver takes it over. Given up on before that, a channel the other end may
// still hold — its OPEN went out, and no close came back for it — is closed
// there first, on the connection it was opened on: otherwise it keeps a place
// in both ends' count of channels until that connection goes. One the other
// end (or the connection's loss) closed already, or whose OPEN never went out,
// is only let go of here.
import assert from "node:assert/strict";
import test from "node:test";
import type { Frame } from "../src/lib/e2e/index.js";
import { ChannelOpening } from "../src/lib/hub/machine-helpers.js";
import { FakeStreamLink } from "./stream-fixtures.js";

const types = (link: FakeStreamLink) => link.sent.map((f) => f.type);

test("given up on with no answer, a channel whose OPEN went out is closed at the other end, then let go of here", () => {
  const link = new FakeStreamLink();
  const opening = new ChannelOpening(link, () => undefined);
  opening.open("m-1");
  assert.deepEqual(types(link), ["open"]);
  opening.release();
  assert.deepEqual(types(link), ["open", "close"]);
  assert.equal((link.sent[1] as Extract<Frame, { type: "close" }>).ch, opening.ch);
  assert.ok(!link.routes.has(opening.ch), "and let go of here");
});

test("a channel the other end closed, or the connection's loss closed, is only let go of here", () => {
  const link = new FakeStreamLink();
  const heard: Frame[] = [];
  const refused = new ChannelOpening(link, (f) => heard.push(f));
  refused.open("m-1");
  link.deliver({ type: "close", ch: refused.ch, code: 4404, reason: "offline" });
  refused.release();
  assert.deepEqual(types(link), ["open"]);
  assert.equal(heard.length, 1, "its owner hears the close");
  const lost = new ChannelOpening(link, () => undefined);
  lost.open("m-1");
  // The connection goes: every route hears it, and the next connection knows nothing of this channel.
  link.drop();
  link.reopen();
  lost.release();
  assert.deepEqual(types(link), ["open", "open"], "nothing is closed on another connection");
});

test("an OPEN that never went out closes nothing; a close said once is not said again", () => {
  const link = new FakeStreamLink();
  link.state = "closed";
  const unsent = new ChannelOpening(link, () => undefined);
  unsent.open("m-1");
  unsent.release();
  assert.deepEqual(link.sent, []);
  link.state = "open";
  const renewed = new ChannelOpening(link, () => undefined);
  renewed.open("m-1");
  renewed.close("a renewed key");
  renewed.release();
  assert.deepEqual(types(link), ["open", "close"]);
  assert.equal((link.sent[1] as Extract<Frame, { type: "close" }>).reason, "a renewed key");
});
