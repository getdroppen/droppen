// Signing in by e-mail, below the pages (`lib/hub/email-sign-in.ts`): whether
// the hub sends links, its three calls, what its refusals mean, a link pasted
// into the page, and who the browser that opens one is signed in as already.
import assert from "node:assert/strict";
import { test } from "node:test";
import { AccountError, CloudAccount } from "../src/lib/hub/account.js";
import { HubApi, HubApiError, type HubSession, knownClientKey } from "../src/lib/hub/api.js";
import { askEmailSignIn, askForLink, linkTrouble, lookAtLink, pastedLinkToken, redeemLink, sameAddress, signedInHere, signInOver } from "../src/lib/hub/email-sign-in.js";

const TOKEN = "v1.AbC-123.1790000000000.tagTAG_-9";
const answer = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

test("links are offered when the hub says `true` and nothing else", async () => {
  const says = (value: unknown, status = 200) => askEmailSignIn((async () => answer(status, value)) as typeof fetch);
  assert.equal(await says({ email_sign_in: true }), true);
  for (const value of [{}, { email_sign_in: false }, { email_sign_in: "true" }, { email_sign_in: 1 }, { email_sign_in: null }, null, [], "true"]) assert.equal(await says(value), false, JSON.stringify(value));
  assert.equal(await says({ email_sign_in: true }, 404), false);
  assert.equal(await askEmailSignIn((async () => new Response("<!doctype html>")) as typeof fetch), false, "a page, not the document");
  assert.equal(await askEmailSignIn((async () => Promise.reject(new TypeError("offline"))) as typeof fetch), false);
});

test("a hub that does not answer in time sends none", async () => {
  const slow = ((_url: string, init: RequestInit) => new Promise((_, reject) => init.signal!.addEventListener("abort", () => reject(init.signal!.reason)))) as unknown as typeof fetch;
  assert.equal(await askEmailSignIn(slow, 20), false);
});

/** A hub of the test's own: what was asked of it, and the next answer. */
function hub(next: () => Response) {
  const sent: { path: string; body: unknown; bearer: string | null }[] = [];
  const api = new HubApi("https://hub.test", (async (input: string | URL | Request, init?: RequestInit) => {
    const request = input instanceof Request ? input : new Request(String(input), init);
    const raw = await request.text();
    sent.push({ path: `${request.method} ${new URL(request.url).pathname}`, body: raw ? JSON.parse(raw) : null, bearer: request.headers.get("authorization") });
    return next();
  }) as never);
  return { api, sent };
}

test("asking, looking and using: each one call, the address or the token in its body, and no session with it", async () => {
  const ask = hub(() => answer(202, { expires_in_ms: 900_000 }));
  await askForLink(ask.api, "someone@example.test");
  assert.deepEqual(ask.sent, [{ path: "POST /v1/login/email", body: { email: "someone@example.test" }, bearer: null }]);
  const look = hub(() => answer(200, { email: "someone@example.test", expires_in_ms: 60_000 }));
  assert.deepEqual(await lookAtLink(look.api, TOKEN), { email: "someone@example.test", expiresInMs: 60_000 });
  assert.deepEqual(look.sent, [{ path: "POST /v1/login/email/look", body: { token: TOKEN }, bearer: null }]);
  const use = hub(() => answer(200, { account: "a-1", token: "login-1", expires_ms: 5, email_verified: true, verification: "required" }));
  assert.deepEqual(await redeemLink(use.api, TOKEN), { account: "a-1", token: "login-1", expiresMs: 5, emailVerified: true, verification: "required" });
  assert.deepEqual(use.sent, [{ path: "POST /v1/login/email/redeem", body: { token: TOKEN }, bearer: null }]);
});

test("using a link leaves the known-client token this browser keeps for the address as it is", async () => {
  const values = new Map<string, string>([[(await knownClientKey("someone@example.test"))!, "kc-kept"]]);
  const before = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const storage = { getItem: (k: string) => values.get(k) ?? null, setItem: (k: string, v: string) => void values.set(k, v), removeItem: (k: string) => void values.delete(k) };
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: storage });
  try {
    // Even from a hub that gave one: nobody proved the password.
    const { api } = hub(() => answer(200, { account: "a-1", token: "login-1", expires_ms: 5, known_client: "kc-of-the-link" }));
    await redeemLink(api, TOKEN);
    assert.deepEqual([...values.values()], ["kc-kept"]);
    // The same storage does take one from a password sign-in.
    await hub(() => answer(200, { account: "a-1", token: "login-1", expires_ms: 5, known_client: "kc-of-the-password" })).api.login("someone@example.test", "a password");
    assert.deepEqual([...values.values()], ["kc-of-the-password"]);
  } finally {
    if (before) Object.defineProperty(globalThis, "localStorage", before);
  }
});

test("what cannot be a link's token is refused here, and the hub is not asked", async () => {
  const { api, sent } = hub(() => answer(200, {}));
  for (const token of ["", "hello there", "v1.x", `${TOKEN}\n`, "v2.a.1.b", `v1.${"a".repeat(65)}.1.b`, `v1.a.1.${"b".repeat(200)}`]) {
    for (const call of [lookAtLink, redeemLink]) await assert.rejects(call(api, token), (e) => linkTrouble(e).kind === "invalid", JSON.stringify(token));
  }
  assert.deepEqual(sent, []);
});

test("a hub that does not say whose link it is gives nothing to say yes to", async () => {
  await assert.rejects(lookAtLink(hub(() => answer(200, { expires_in_ms: 5 })).api, TOKEN), (e) => e instanceof HubApiError && e.code === "bad_sign_in_link");
});

/** What no address is: the page would say it as whose account this is. */
const NO_ADDRESS = [
  "",
  "   ",
  "Click sign in to go on",
  "someone@example.test, then click sign in",
  "someone",
  "@example.test",
  "someone@",
  "someone@example.test@example.test",
  "some\u00a0one@example.test",
  "someone@example.test\nclick",
  "some\u0000one@example.test",
  "some\u007fone@example.test",
  "some\u0085one@example.test",
  // Not drawn at all, or as a gap: words may stand behind them, or nothing on either side.
  "\u200b@\u200b",
  "someone@example.test\u200bclick",
  "some\u00adone@example.test",
  "\u3164@example.test",
  // Turned about: drawn as another address than it is.
  ...["\u061c", "\u200e", "\u200f", "\u202a", "\u202e", "\u2066", "\u2069"].map((turn) => `${turn}someone@example.test`),
  `${"a".repeat(255 - "@example.test".length)}@example.test`,
  `${"a".repeat(100_000)}@example.test`,
];
/** Addresses all the same: of any script, and as long as one may be. */
const ADDRESSES = [
  "someone@example.test",
  "a.b!#$%&'*+-/=?^_`{|}~z@example.test",
  "josé.müller@exämple.test",
  "用户@例子.测试",
  "пользователь@пример.испытание",
  "مستخدم@مثال.اختبار",
  "उपयोगकर्ता@उदाहरण.परीक्षा",
  "me@xn--bcher-kva.example",
  `${"a".repeat(254 - "@example.test".length)}@example.test`,
];

test("words, a page full of them or characters that turn the text about are not whose link it is; an address of any script is", async () => {
  const look = (email: unknown) => lookAtLink(hub(() => answer(200, { email, expires_in_ms: 60_000 })).api, TOKEN);
  for (const email of NO_ADDRESS) await assert.rejects(look(email), (e) => e instanceof HubApiError && e.code === "bad_sign_in_link" && linkTrouble(e).kind === "unavailable", JSON.stringify(email.slice(0, 60)));
  for (const email of ADDRESSES) assert.equal((await look(email)).email, email);
});

test("a link the hub says has no time left does not work any more", async () => {
  for (const left of [0, -5]) await assert.rejects(lookAtLink(hub(() => answer(200, { email: "someone@example.test", expires_in_ms: left })).api, TOKEN), (e) => linkTrouble(e).kind === "invalid");
});

test("each refusal is what it means for the person, never the hub's words", () => {
  const of = (status: number, code: string, extra: Partial<HubApiError> = {}) => linkTrouble(Object.assign(new HubApiError(status, code, "in the hub's own words"), extra));
  assert.deepEqual(of(404, "sign_in_link_invalid"), { kind: "invalid" });
  assert.deepEqual(of(409, "sign_in_link_used"), { kind: "used" });
  assert.deepEqual(of(403, "email_sign_in_off"), { kind: "off" });
  assert.deepEqual(of(404, "not_found"), { kind: "off" }, "a hub from before links");
  for (const code of ["turnstile_required", "turnstile_retry", "turnstile_failed"]) assert.deepEqual(of(403, code), { kind: "human" });
  assert.deepEqual(of(429, "rate", { retryAfterMs: 90_000 }), { kind: "rate", retryAfterMs: 90_000 });
  assert.deepEqual(of(429, "rate"), { kind: "rate", retryAfterMs: null });
  assert.deepEqual(of(400, "bad_request"), { kind: "address" });
  assert.deepEqual(of(503, "unavailable"), { kind: "unavailable" });
  assert.deepEqual(linkTrouble(new TypeError("Failed to fetch")), { kind: "offline" });
});

test("a link pasted into the page: its token, on whatever host, and nothing else of what was pasted", () => {
  const link = `https://my.example.test/signin#t=${TOKEN}`;
  for (const text of [link, `  ${link}\n`, `<${link.replace("my.", "other.")} `, `Sign in to Droppen: ${link} (15 minutes)`, `/signin#x=1&t=${TOKEN}`, link.replace(TOKEN, encodeURIComponent(TOKEN))]) assert.equal(pastedLinkToken(text), TOKEN, text);
  for (const text of ["", "hello", "https://my.example.test/signin", "https://my.example.test/signin#t=", "https://my.example.test/signin#t=nope", TOKEN, `https://my.example.test/signin?t=${TOKEN}`]) assert.equal(pastedLinkToken(text), null, text);
});

test("a link pasted with the mail's text round it: what stands right behind it is not of it, and another `#` before it is not it", () => {
  const link = `https://my.example.test/signin#t=${TOKEN}`;
  for (const behind of [">", ".", ",", ")", "]", '"', "'", ">.", "。", "）", "」", "&utm=1", ">\nThe link works for 15 minutes."]) assert.equal(pastedLinkToken(`<${link}${behind}`), TOKEN, behind);
  for (const before of ["#123 ", "Re: ticket #123, #456: ", "#", "https://mail.example.test/#inbox\n", "https://mail.example.test/#t=1\n", "see #5:"]) assert.equal(pastedLinkToken(before + link), TOKEN, before);
  assert.equal(pastedLinkToken(`# Sign in\n\n[Sign in](${link}). Not you? Close it.\n\n#droppen\n`), TOKEN);
  // Cut short or run on, it is still no link; and never one the hub would not take for its length.
  for (const text of ["#1 #2 #t=nope", `#t=v1.a.1.${"b".repeat(200)}`, `#t=v1.${"a".repeat(65)}.1.b`, "#t=v1.a.1.>"]) assert.equal(pastedLinkToken(text), null, text);
});

test("two spellings of one address are one account's", () => {
  assert.equal(sameAddress("Someone@Example.test ", "someone@example.test"), true);
  assert.equal(sameAddress("someone@example.test", "someone.else@example.test"), false);
});

// ------------------------------------------------------------ who is signed in here

const kept: HubSession = { account: "a-1", token: "ds-1", expiresMs: Date.now() + 60_000, device: "d-1" };

/** An account as opened from the kept session, as far as this asks it. */
function account(over: Record<string, unknown> = {}) {
  let stopped = 0;
  const it = {
    session: kept,
    refusal: null,
    forked: null,
    standing: "active",
    pinned: true,
    chain: {},
    api: { me: async () => ({ email: { address: "someone@example.test" } }) },
    stopSession: () => void stopped++,
    ...over,
  };
  return { it: it as unknown as CloudAccount, stopped: () => stopped };
}

test("who the browser is signed in as is asked of the hub, and the account it opened for that is stopped", async () => {
  const { it, stopped } = account();
  const here = await signedInHere(kept, async () => it);
  assert.deepEqual({ ...here, account: undefined }, { kind: "in", email: "someone@example.test", waiting: false, account: undefined });
  assert.equal(stopped(), 1);
  const waiting = await signedInHere(kept, async () => account({ standing: "absent" }).it);
  assert.equal(waiting.kind === "in" && waiting.waiting, true, "signed in, and not let in yet");
  const fresh = await signedInHere(kept, async () => account({ standing: "absent", chain: null }).it);
  assert.equal(fresh.kind === "in" && fresh.waiting, false, "an account nobody set up yet waits for no one");
});

test("nobody is: no session, one that is over, or one refused before it was ever let in", async () => {
  assert.deepEqual(await signedInHere(null, () => assert.fail("nothing to open")), { kind: "nobody" });
  for (const error of [new AccountError("refused", "sign in again"), new HubApiError(401, "unauthorized", "")]) assert.deepEqual(await signedInHere(kept, () => Promise.reject(error)), { kind: "nobody" });
  assert.deepEqual(await signedInHere(kept, async () => account({ refusal: "denied", standing: "absent" }).it), { kind: "nobody" });
});

test("a state with a page of its own is left to that page, and one that cannot be told now is no answer", async () => {
  for (const over of [{ standing: "removed" }, { forked: "another history" }, { refusal: "deleted" }, { refusal: "denied" }]) {
    const { it, stopped } = account(over);
    assert.deepEqual(await signedInHere(kept, async () => it), { kind: "app" }, JSON.stringify(over));
    assert.equal(stopped(), 1);
  }
  for (const error of [new TypeError("Failed to fetch"), new HubApiError(503, "unavailable", ""), new HubApiError(429, "rate", "")]) await assert.rejects(signedInHere(kept, () => Promise.reject(error)));
  const { it, stopped } = account({ api: { me: () => Promise.reject(new TypeError("Failed to fetch")) } });
  await assert.rejects(signedInHere(kept, async () => it));
  assert.equal(stopped(), 1, "stopped all the same");
});

test("an account the hub does not say the address of, or says anything else for, is not told: no answer either", async () => {
  for (const address of [null, ...NO_ADDRESS]) {
    const { it, stopped } = account({ api: { me: async () => ({ email: { address } }) } });
    await assert.rejects(signedInHere(kept, async () => it), HubApiError, JSON.stringify(address?.slice(0, 60)));
    assert.equal(stopped(), 1);
  }
  for (const address of ADDRESSES) {
    const here = await signedInHere(kept, async () => account({ api: { me: async () => ({ email: { address } }) } }).it);
    assert.equal(here.kind === "in" && here.email, address);
  }
});

test("a kept sign-in is over when the hub or this browser says so, not when it cannot be told", () => {
  assert.equal(signInOver(new AccountError("refused", "sign in again")), true);
  assert.equal(signInOver(new HubApiError(401, "unauthorized", "")), true);
  for (const error of [new AccountError("fork", "another history"), new HubApiError(401, "clock_skew", ""), new HubApiError(403, "email_sign_in_off", ""), new HubApiError(503, "unavailable", ""), new TypeError("Failed to fetch")]) assert.equal(signInOver(error), false, String(error));
});
