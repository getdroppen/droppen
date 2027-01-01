// droppen.app/pricing (`features/landing/pricing.tsx`), its waitlist form
// (`waitlist.tsx`) and the privacy notice (`privacy.tsx`).
import * as React from "react";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { landingBundles } from "../src/features/landing/copy.js";
import DownloadPage from "../src/features/landing/download.js";
import LandingPage from "../src/features/landing/landing.js";
import PricingPage, { planOfSearch } from "../src/features/landing/pricing.js";
import { gb, PLAN_NUMBERS, PRO_PRICE, THROTTLED_KB_PER_SEC, yearlySaving } from "../src/features/landing/pricing-plans.js";
import { SIGNUP_COPY } from "../src/features/landing/signup-copy.js";
import PrivacyPage, { PRIVACY_UPDATED, PROVIDER_LOG_DAYS, UNVERIFIED_ACCOUNT_DAYS } from "../src/features/landing/privacy.js";
import { PLAN_TABLE } from "../src/lib/hub/plan.js";
import { bootRoute, frontPage, isAuthPath, isFrontPath, PRICING_PATH, PRIVACY_PATH, publicPage } from "../src/features/landing/route.js";
import { PRIVACY_EMAIL } from "../src/features/landing/page-kit.js";
import { looksLikeEmail, submitWaitlist, type WaitlistState, waitlistProblem } from "../src/features/landing/waitlist.js";
import { HubApi, HubApiError, type SignupMode, type WaitlistPlan } from "../src/lib/hub/api.js";
import { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } from "../src/i18n/cloud-devices.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { makeI18n } from "./render.js";

const app = { "zh-CN": { ...cloudDevicesZhCN, ...zhCN }, "zh-TW": { ...cloudDevicesZhTW, ...zhTW }, ja: { ...cloudDevicesJa, ...ja } };
const i18n = makeI18n({
  lng: "zh-CN",
  resources: {
    en: { translation: {} },
    // As the page adds them: the app's wording wins where both have a key.
    "zh-CN": { translation: { ...landingBundles["zh-CN"], ...app["zh-CN"] } },
    "zh-TW": { translation: { ...landingBundles["zh-TW"], ...app["zh-TW"] } },
    ja: { translation: { ...landingBundles.ja, ...app.ja } }
  },
  keySeparator: false,
  nsSeparator: false
});

// The page reads `?plan=` off the address.
const place = { search: "", pathname: "/pricing", origin: "https://droppen.app", hash: "" };
Object.assign(globalThis, { location: place });

/** A hub that never answers: the static render never sends. */
const silent = { joinWaitlist: async () => undefined };

function draw(lng: string, opts: { signedIn?: boolean; waitlist?: WaitlistState; search?: string; signup?: SignupMode } = {}): string {
  void i18n.changeLanguage(lng);
  place.search = opts.search ?? "";
  return renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <PricingPage signedIn={opts.signedIn} api={silent} waitlist={opts.waitlist} signup={opts.signup} />
    </I18nextProvider>,
  );
}

function drawPrivacy(lng: string): string {
  void i18n.changeLanguage(lng);
  return renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <PrivacyPage />
    </I18nextProvider>,
  );
}

const text = (html: string) =>
  html
    .replace(/<[^>]+>/g, " ")
    .replace(/&#x27;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&amp;/g, "&")
    .replace(/\s+/g, " ");
const primaries = (html: string) => (html.match(/data-variant="primary"/g) ?? []).length;
/** The part of `html` from `id="from"` to `id="to"`. */
const part = (html: string, from: string, to?: string) => {
  const start = html.indexOf(`id="${from}"`);
  assert.ok(start > 0, from);
  return html.slice(start, to ? html.indexOf(`id="${to}"`, start) : undefined);
};

test("the pricing page leads with what you get, in zh-CN first", () => {
  const words = text(draw("zh-CN"));
  for (const line of [
    "免费开始，需要更多时升级 Pro",
    "端到端加密：我们的服务器无法读取你的会话、代码和终端",
    "价格以美元计。Pro 尚未开放购买；在你决定付款之前，不会产生任何费用。",
    "仅本地",
    "免费版",
    "可运行 AI 的设备",
    "设备总数",
    "离线天数",
    "最近 7 天",
    "最近 30 天",
    "离线副本存储",
    "5 GiB",
    "100 GiB",
    "每月流量",
    "10 GB，超出后限速至 256 KB/s",
    "100 GB，超出部分按量计费",
    "尚未开售 · 计划年付 $96（省 20%）",
    "加入等候名单",
    "留下邮箱，Pro 开放时通知",
    "常见问题",
    "每月流量额度用完后会怎样？",
    "「仅本地」是什么意思？",
    "可以自行部署吗？",
    "Droppen 客户端以 AGPL-3.0 开源",
    "何时可以付费开通 Pro？",
  ]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  assert.match(words, /\$10 美元 \/ 月/);
});

test("in English, and every number on the page is a plan's own", () => {
  const html = draw("en");
  const words = text(html);
  const { free, pro } = PLAN_NUMBERS;
  for (const line of [
    "Start free. Go Pro when you need more.",
    "End-to-end encrypted: our servers can't read your sessions, code or terminals",
    "Local only",
    "Devices that run AI",
    "All your devices",
    "That device (other devices through an SSH tunnel or Tailscale)",
    "Offline days",
    "Sessions your phone can read",
    `${free.retentionDays} days`,
    `${pro.retentionDays} days`,
    "Offline copy storage",
    "Near the limit, the oldest copies are removed; when full, copies stop updating.",
    `${gb(free.storageBytes)} GiB`,
    `${gb(pro.storageBytes)} GiB`,
    "A month's transfer",
    "Through our servers",
    `${gb(free.transferBytes)} GB, then ${THROTTLED_KB_PER_SEC} KB/s`,
    `${gb(pro.transferBytes)} GB, then billed by use`,
    `$${PRO_PRICE.monthly} USD / month`,
    `Not on sale yet · planned $${PRO_PRICE.yearly} a year (save ${yearlySaving()}%)`,
    `past ${gb(free.transferBytes)} GB that traffic slows to ${THROTTLED_KB_PER_SEC} KB/s`,
    `past ${gb(pro.transferBytes)} GB is billed by use`,
    "End-to-end encrypted",
    "Prices in US dollars. Pro is not on sale yet, and nothing is charged before you choose to pay.",
    "What if a device stays offline for longer?",
    // Only the client is open source: Droppen Hub is not.
    "The Droppen client is open source under the AGPL-3.0",
    "is not open source and cannot be self-hosted.",
  ]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  // The user's decision of 2026-10-19: $10 a month, $96 a year.
  assert.deepEqual(PRO_PRICE, { monthly: 10, yearly: 96 });
  assert.equal(yearlySaving(), 20);
  // Pro is not on sale yet, so it carries no "Recommended" badge and page descriptions mark it planned.
  assert.doesNotMatch(words, /\bRecommended\b/);
  for (const mode of ["open", "invite", "closed"] as const) {
    assert.ok(SIGNUP_COPY[mode].pricingDescription.includes("Pro (planned)"), mode);
  }
  // Every plan says it is end-to-end encrypted: the compare table's last row has a mark in each column.
  const compare = part(html, "compare", "waitlist");
  const encrypted = compare.slice(compare.indexOf("End-to-end encrypted"));
  assert.equal((encrypted.match(/>included</g) ?? []).length, 3);
  for (const id of ["plans", "compare", "waitlist", "faq"]) assert.match(html, new RegExp(`id="${id}"`));
});

test("the questions are one accordion: closed until asked, one panel at a time, every answer kept in the page", () => {
  const faq = part(draw("en"), "faq");
  assert.ok(text(faq).includes("FAQ"));
  assert.equal((faq.match(/data-testid="faq-item"/g) ?? []).length, 6);
  assert.equal((faq.match(/<button[^>]*aria-expanded="false"/g) ?? []).length, 6);
  assert.equal((faq.match(/<div[^>]*hidden=""[^>]*role="region"/g) ?? []).length, 6);
  assert.doesNotMatch(faq, /aria-expanded="true"/);
  // Kept mounted: the answer is in the page even while its panel is hidden.
  assert.match(faq, /<div[^>]*hidden=""[^>]*role="region"/);
  const words = text(faq);
  for (const line of [
    "What happens when I use up a month's transfer?",
    "Only what goes through our servers counts",
    "What does “local only” mean?",
    "It is just as safe on every plan: all of them are end-to-end encrypted the same way, and our servers have no key to your sessions, your code or your terminals. In a browser you also trust the page code we serve; the security page says what that means. A plan only changes how much we keep and carry for you, never who can read it.",
  ]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  assert.doesNotMatch(words, /we can't read your sessions/i);
  assert.match(faq, /<p class="max-w-prose text-base leading-6 text-muted">It is just as safe on every plan:[^<]*<a href="\/security"[^>]*data-testid="pricing-faq-security"[^>]*>the security page<\/a>/);
  for (const lng of ["zh-CN", "zh-TW", "ja"]) {
    const localizedFaq = part(draw(lng), "faq");
    assert.match(localizedFaq, /<p class="max-w-prose text-base leading-6 text-muted">[^<]*<a href="\/security"[^>]*data-testid="pricing-faq-security"[^>]*>/, lng);
    assert.doesNotMatch(localizedFaq, /<security>|<\/security>/, lng);
  }
});

test("nothing can be bought yet: no checkout, and the comparison carries no actions", () => {
  for (const lng of ["en", "zh-CN", "zh-TW", "ja"]) {
    for (const signup of ["open", "invite", "closed"] as const) {
      const html = draw(lng, { signup });
      assert.doesNotMatch(html, /stripe|checkout|buy now|subscribe/i, lng);
      for (const gone of ["plan-local-download", "plan-free-signup", "plan-free-waitlist", "plan-free-open", "plan-pro-waitlist"]) {
        assert.doesNotMatch(html, new RegExp(`data-testid="${gone}"`), `${lng} (${signup}): ${gone}`);
      }
    }
  }
  const words = text(draw("en"));
  assert.ok(words.includes("Join the waitlist"));
});

test("one primary action on the page: the waitlist form's, whatever the sign-up mode", () => {
  for (const [lng, signup] of [
    ["en", "open"],
    ["zh-CN", "open"],
    ["zh-TW", "invite"],
    ["ja", "closed"],
  ] as const) {
    const html = draw(lng, { signup });
    assert.equal(primaries(html), 1, `${lng}: one primary`);
    assert.equal(primaries(part(html, "plans", "waitlist")), 0, `${lng}: the comparison has no actions`);
    assert.equal(primaries(part(html, "waitlist", "faq")), 1, `${lng}: the form`);
    assert.match(part(html, "waitlist", "faq"), /<button type="submit" data-variant="primary" [^>]*data-testid="waitlist-submit"/);
  }
});

test("by invite, the form starts on Free, or on Pro when the address says so", () => {
  assert.equal(planOfSearch(""), "free");
  assert.equal(planOfSearch("?plan=pro"), "pro");
  assert.equal(planOfSearch("?plan=internal"), "free");
  const checked = (html: string) => /<input type="radio"[^>]*name="plan" checked=""[^>]*value="(\w+)"/.exec(html)?.[1];
  assert.equal(checked(draw("en", { signup: "invite" })), "free");
  assert.equal(checked(draw("en", { signup: "invite", search: "?plan=pro" })), "pro");
  // The plan choice is two native radios in a fieldset, named for screen readers.
  const html = draw("en", { signup: "invite" });
  assert.equal((html.match(/<input type="radio"[^>]*name="plan"/g) ?? []).length, 2);
  assert.match(html, /<fieldset[^>]*><legend[^>]*><span[^>]*>Plan<\/span><\/legend>/);
  assert.match(html, /data-testid="waitlist-form" data-plan="free"/);
  // An address, then the action, on one row, and no label over the field: its example shows what
  // to type, and its own name is what a screen reader hears.
  assert.doesNotMatch(html, /<label[^>]*for="waitlist-email"/);
  assert.match(html, /<input [^>]*id="waitlist-email" type="email" autoComplete="email" inputMode="email"[^>]*required=""[^>]*placeholder="you@example.com" aria-label="E-mail address"[^>]*name="email"/);
  assert.doesNotMatch(html, /waitlist-privacy|No confirmation mail/);
});

test("open sign-up: the form is Pro's alone — no plan to choose, whatever the address says — and the page never speaks of invites", () => {
  for (const search of ["", "?plan=free", "?plan=pro"]) {
    const html = draw("en", { search });
    assert.doesNotMatch(html, /<input type="radio"/, search);
    assert.doesNotMatch(html, /<fieldset/, search);
    assert.match(html, /data-testid="waitlist-form" data-plan="pro"/, search);
  }
  const words = text(draw("en"));
  for (const line of ["Sign up with an e-mail address", "Leave your address, and we'll write when Pro opens"]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  assert.doesNotMatch(words, /invite/i);
  for (const [lng, invite] of [["zh-CN", /邀请/], ["zh-TW", /邀請/], ["ja", /招待/]] as const) {
    assert.doesNotMatch(text(draw(lng)), invite, lng);
    assert.match(text(draw(lng, { signup: "invite" })), invite, `${lng}: by invite it says so`);
  }
  // By invite, as before.
  const invited = text(draw("en", { signup: "invite" }));
  for (const line of ["Sign-up is by invite for now", "Leave your address, and we'll write when it's your turn"]) {
    assert.ok(invited.includes(line), `invite missing: ${line}`);
  }
});

test("closed sign-up: closed for now, Free's waitlist and Pro's, and no invite code anywhere", () => {
  const html = draw("en", { signup: "closed" });
  const words = text(html);
  for (const line of ["Sign-up is closed for now", "Leave your address, and we'll write when sign-up or Pro opens"]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  assert.doesNotMatch(words, /invite/i);
  assert.doesNotMatch(words, /your turn/, "no queue: sign-up is closed, not rationed");
  assert.doesNotMatch(html, /data-testid="plan-(free|pro)-(signup|waitlist)"/);
  assert.equal((html.match(/<input type="radio"[^>]*name="plan"/g) ?? []).length, 2);
  assert.ok(text(draw("en", { signup: "closed", waitlist: { kind: "done", plan: "free" } })).includes("You're on the list: we'll e-mail you when sign-up opens."));
  assert.ok(text(draw("en", { signup: "closed", waitlist: { kind: "done", plan: "pro" } })).includes("You're on the list: we'll e-mail you when Pro opens."));
  for (const [lng, line, invite] of [
    ["zh-CN", "目前暂停注册", /邀请/],
    ["zh-TW", "目前暫停註冊", /邀請/],
    ["ja", "現在、新規登録を停止しています。", /招待/],
  ] as const) {
    const said = text(draw(lng, { signup: "closed" }));
    assert.ok(said.includes(line), `${lng}: ${line}`);
    assert.doesNotMatch(said, invite, `${lng}: no invite`);
  }
});

test("the plans are facts, not buttons: signed in or not, the waitlist form is the page's way in", () => {
  for (const signedIn of [false, true]) {
    const html = draw("en", { signedIn });
    for (const gone of ["plan-local-download", "plan-free-signup", "plan-free-waitlist", "plan-free-open", "plan-pro-waitlist"]) {
      assert.doesNotMatch(html, new RegExp(`data-testid="${gone}"`), `${signedIn}: ${gone}`);
    }
    assert.match(html, /data-testid="waitlist-form"/, String(signedIn));
  }
  // The header still changes with the session: its account button says sign in or open the app.
  assert.match(draw("en"), /aria-label="Sign in"/);
  assert.match(draw("en", { signedIn: true }), /aria-label="Open app"/);
});

test("joined: the form says you're on the list and what comes next, in each language", () => {
  const joined = (lng: string, plan: WaitlistPlan, signup: SignupMode = "open") => text(draw(lng, { signup, waitlist: { kind: "done", plan } }));
  assert.ok(joined("en", "free", "invite").includes("You're on the list: we'll e-mail you an invite."));
  assert.ok(joined("en", "free", "open").includes("You're on the list: we'll e-mail you when Pro opens."));
  assert.ok(joined("en", "pro").includes("You're on the list: we'll e-mail you when Pro opens."));
  assert.ok(joined("en", "pro").includes(`To be taken off the list, write to ${PRIVACY_EMAIL}.`));
  assert.ok(joined("zh-CN", "free", "invite").includes("你已在名单上，我们会把邀请发到你的邮箱。"));
  assert.ok(joined("zh-CN", "pro").includes("你已在名单上，Pro 开放时我们会发邮件通知你。"));
  assert.ok(joined("zh-TW", "free", "invite").includes("你已在名單上，我們會把邀請寄到你的信箱。"));
  assert.ok(joined("ja", "pro").includes("登録しました。Pro が始まったらメールでお知らせします。"));
  const html = draw("en", { waitlist: { kind: "done", plan: "pro" } });
  assert.match(html, /role="status" data-testid="waitlist-done" data-plan="pro"/);
  assert.doesNotMatch(html, /data-testid="waitlist-form"/, "the form gives way to the answer");
});

test("refused: each reason in words, as an alert by the field", () => {
  const refused = (lng: string, state: WaitlistState) => {
    const html = draw(lng, { waitlist: state });
    assert.match(html, /role="alert" data-signal="failed" data-testid="waitlist-error"/);
    assert.match(html, /aria-describedby="waitlist-error"/);
    return text(html);
  };
  assert.ok(refused("en", { kind: "error", reason: "email" }).includes("That does not look like an e-mail address. Check it and try again."));
  assert.ok(refused("en", { kind: "error", reason: "disposable" }).includes("Use an address you keep: throwaway mail providers are not accepted."));
  assert.ok(refused("en", { kind: "error", reason: "rate", retryMinutes: 12 }).includes("Too many tries from your network. Try again in 12 min."));
  assert.ok(refused("en", { kind: "error", reason: "unreachable" }).includes("Could not reach Droppen. Check your connection and try again."));
  assert.ok(refused("zh-CN", { kind: "error", reason: "rate", retryMinutes: 3 }).includes("你所在的网络尝试次数太多，请 3 分钟后再试。"));
  assert.ok(refused("zh-CN", { kind: "error", reason: "email" }).includes("这看起来不像邮箱地址，检查一下再试。"));
  assert.ok(refused("ja", { kind: "error", reason: "disposable" }).includes("使い捨てメールは受け付けていません。"));
  assert.match(draw("en", { waitlist: { kind: "error", reason: "email" } }), /aria-invalid="true"/);
  assert.doesNotMatch(draw("en", { waitlist: { kind: "error", reason: "unreachable" } }), /aria-invalid/);
  // Sending: the button waits.
  assert.match(draw("en", { waitlist: { kind: "sending" } }), /data-testid="waitlist-submit" disabled=""/);
});

test("submitting: what is not an address is never sent; the hub's refusals become reasons", async () => {
  const sent: unknown[] = [];
  const ok = { joinWaitlist: async (input: unknown) => void sent.push(input) };
  assert.deepEqual(await submitWaitlist(ok, { email: "not an address", plan: "free" }), { kind: "error", reason: "email" });
  assert.deepEqual(await submitWaitlist(ok, { email: "", plan: "pro" }), { kind: "error", reason: "email" });
  assert.equal(sent.length, 0);
  assert.deepEqual(await submitWaitlist(ok, { email: "  ada@example.com ", plan: "pro", locale: "zh-CN" }), { kind: "done", plan: "pro" });
  assert.deepEqual(sent, [{ email: "ada@example.com", plan: "pro", locale: "zh-CN" }]);
  const refusing = (error: unknown) => ({
    joinWaitlist: async () => {
      throw error;
    },
  });
  assert.deepEqual(await submitWaitlist(refusing(new HubApiError(429, "rate", "too many", { retryAfterMs: 11 * 60_000 + 1 })), { email: "a@b.co", plan: "free" }), {
    kind: "error",
    reason: "rate",
    retryMinutes: 12,
  });
  assert.deepEqual(waitlistProblem(new HubApiError(429, "rate", "too many")), { reason: "rate", retryMinutes: 1 });
  assert.deepEqual(waitlistProblem(new HubApiError(400, "disposable_email", "x")), { reason: "disposable" });
  assert.deepEqual(waitlistProblem(new HubApiError(400, "bad_request", "that is not an e-mail address")), { reason: "email" });
  assert.deepEqual(waitlistProblem(new HubApiError(503, "unavailable", "x")), { reason: "unreachable" });
  assert.deepEqual(waitlistProblem(new TypeError("Failed to fetch")), { reason: "unreachable" });
  for (const good of ["a@b.co", "First.Last+droppen@gmail.com", " x@sub.example.org "]) assert.ok(looksLikeEmail(good), good);
  for (const bad of ["", "a", "a@b", "a b@c.de", "@c.de", "a@.de", `${"a".repeat(250)}@c.de`]) assert.ok(!looksLikeEmail(bad), bad);
});

test("the hub client joins with POST /v1/waitlist, with no session and only what was given", async () => {
  const sent: { url: string; method: string; headers: Record<string, string>; body: unknown }[] = [];
  const answers = [{ status: 200, body: { ok: true } }, { status: 429, body: { error: "rate", message: "too many", retry_after_ms: 90_000 } }];
  const fetch = async (input: string, init?: RequestInit): Promise<Response> => {
    sent.push({ url: input, method: init?.method ?? "GET", headers: (init?.headers ?? {}) as Record<string, string>, body: init?.body ? JSON.parse(init.body as string) : undefined });
    const a = answers.shift()!;
    return new Response(JSON.stringify(a.body), { status: a.status, headers: { "content-type": "application/json" } });
  };
  const api = new HubApi("https://hub.test", fetch);
  await api.joinWaitlist({ email: "ada@example.com", plan: "pro", locale: "ja" });
  assert.deepEqual(sent[0], {
    url: "https://hub.test/v1/waitlist",
    method: "POST",
    headers: { "content-type": "application/json" },
    body: { email: "ada@example.com", plan: "pro", locale: "ja" },
  });
  await assert.rejects(api.joinWaitlist({ email: "ada@example.com", plan: "free" }), (e: unknown) => e instanceof HubApiError && e.status === 429 && e.retryAfterMs === 90_000);
  assert.deepEqual(sent[1]!.body, { email: "ada@example.com", plan: "free" }, "no locale when none is given");
});

test("the page reads in zh-TW and ja, with nothing left in English", () => {
  const tw = text(draw("zh-TW"));
  for (const line of ["免費開始，需要更多時升級 Pro", "僅本地", "加入等候名單", "可執行 AI 的裝置", "最近 7 天", "可以自行架設嗎？", "裝置長時間離線會怎樣？"]) assert.ok(tw.includes(line), `zh-TW missing: ${line}`);
  const jp = text(draw("ja"));
  for (const line of ["無料で始めて、必要なら Pro へ。", "ローカルのみ", "ウェイトリストに登録", "AI を実行できるデバイス", "直近 7 日", "セルフホストできますか？", "デバイスが長くオフラインのままだと？"]) assert.ok(jp.includes(line), `ja missing: ${line}`);
  for (const words of [tw, jp, text(draw("zh-CN"))]) {
    assert.doesNotMatch(words, /Join the waitlist|Start free|Local only|Everything in Free|What each plan includes|Before you choose|devices that run AI/);
  }
});

test("product words, not implementation: no relay, no plan keys, and never a machine or a computer", () => {
  for (const lng of ["en", "zh-CN", "zh-TW", "ja"]) {
    const pricing = text(draw(lng));
    assert.doesNotMatch(pricing, /\brelays?\b|hosts\.max|devices\.max|entitlement|中继|中繼|中継|机器|機器|电脑|電腦|マシン|コンピュータ|\bmachines?\b|\bcomputers?\b/i, `${lng}: pricing`);
    assert.doesNotMatch(pricing, /(?<![A-Za-z])hub(?![A-Za-z])/, `${lng}: pricing lower-case hub`);
    // The privacy notice names Droppen relays (provider and city only, never node names, domains or IPs).
    const privacy = text(drawPrivacy(lng));
    assert.doesNotMatch(privacy, /hosts\.max|devices\.max|entitlement|机器|機器|电脑|電腦|マシン|コンピュータ|\bmachines?\b|\bcomputers?\b|\b\d{1,3}(?:\.\d{1,3}){3}\b/i, `${lng}: privacy`);
    assert.doesNotMatch(privacy, /(?<![A-Za-z])hub(?![A-Za-z])/, `${lng}: privacy lower-case hub`);
  }
});

test("`/pricing` and `/privacy` are public pages of their own, signed in or not, linked from every public page", () => {
  for (const [path, page] of [
    [PRICING_PATH, "pricing"],
    [PRIVACY_PATH, "privacy"],
  ] as const) {
    assert.equal(publicPage(path), page);
    assert.equal(publicPage(`${path}/`), page);
    assert.equal(frontPage(path), page);
    assert.deepEqual(bootRoute(path, false), { show: page });
    assert.deepEqual(bootRoute(path, true), { show: page });
    assert.ok(isFrontPath(path) && !isAuthPath(path));
  }
  assert.equal(frontPage("/sessions"), null);
  assert.equal(frontPage("/signin"), null);
  void i18n.changeLanguage("en");
  const pages = {
    landing: <LandingPage />,
    download: <DownloadPage availability={{ app: true, linux: true }} hints={{ userAgent: "" }} />,
    pricing: <PricingPage api={silent} />,
    privacy: <PrivacyPage />,
  };
  for (const [name, element] of Object.entries(pages)) {
    const html = renderToStaticMarkup(<I18nextProvider i18n={i18n}>{element}</I18nextProvider>);
    assert.match(html, /<a href="\/pricing"[^>]*data-testid="header-pricing"[^>]*>[\s\S]*?<span[^>]*>Pricing<\/span><\/a>/, `${name}: the header`);
    assert.match(html, /<a href="\/pricing"[^>]*data-testid="footer-pricing"/, `${name}: the footer`);
    assert.match(html, /<a href="\/privacy"[^>]*data-testid="footer-privacy"[^>]*>[\s\S]*?<span[^>]*>Privacy notice<\/span><\/a>/, `${name}: the footer`);
    assert.match(html, /<a href="\/terms#contact"[^>]*data-testid="footer-contact"[^>]*>Contact<\/a>/, `${name}: who to write to`);
  }
  // The landing page's hero does not link the plans (the first screen sells the product, not its price; the owner's call, 2026-10-28): the header and the footer do. By invite, the hero links the waitlist.
  assert.doesNotMatch(renderToStaticMarkup(<I18nextProvider i18n={i18n}><LandingPage /></I18nextProvider>), /data-testid="hero-pricing"/);
  assert.match(renderToStaticMarkup(<I18nextProvider i18n={i18n}><LandingPage signup="invite" /></I18nextProvider>), /<a href="\/pricing#waitlist"[^>]*data-testid="hero-waitlist"[^>]*>No code yet\? Join the waitlist<\/a>/);
  assert.doesNotMatch(renderToStaticMarkup(<I18nextProvider i18n={i18n}><LandingPage signedIn /></I18nextProvider>), /data-testid="hero-(waitlist|pricing)"/);
  void i18n.changeLanguage("zh-CN");
  const cn = renderToStaticMarkup(<I18nextProvider i18n={i18n}><LandingPage /></I18nextProvider>);
  assert.match(cn, /data-testid="header-pricing"[^>]*>[\s\S]*?<span[^>]*>定价<\/span><\/a>/);
  assert.match(cn, /data-testid="footer-privacy"[^>]*>[\s\S]*?<span[^>]*>隐私说明<\/span><\/a>/);
  assert.match(renderToStaticMarkup(<I18nextProvider i18n={i18n}><LandingPage signup="invite" /></I18nextProvider>), /data-testid="hero-waitlist"[^>]*>还没有邀请码？加入等候名单<\/a>/);
});

test("the privacy notice: what the waitlist keeps and why, for how long, how to be removed, and what our servers can and cannot see", () => {
  const html = drawPrivacy("en");
  const words = text(html);
  for (const line of [
    "Your e-mail address, the plan you are waiting for (Free or Pro), the language of the page and when you joined.",
    "We use them only to e-mail you an invite, or to tell you when sign-up or Pro opens.",
    `When you join, our servers do not write your IP address to our database or our own logs. They hold it in memory to limit abuse, for a day at most. Our hosting provider's edge logs do record the IP address and User-Agent of each request, for up to ${PROVIDER_LOG_DAYS} days (see below).`,
    "never more than 12 months after you last joined: older entries are deleted automatically.",
    `To be taken off, write to ${PRIVACY_EMAIL} from that address and we will delete it.`,
    "Your sessions and terminals are encrypted on your devices, and only your devices hold the keys.",
    "If you ask for a sign-in link: when it was asked for, sent and used, and the id of the device it added. This record holds no link, e-mail address, IP address or browser information, and is deleted 2 days after the link runs out",
    "Changes to how you sign in (what happened, when, from which device, and the passkey's name), and when each sign-in link was used. Your devices show the last 30 days; older entries are deleted when the next one is written, or with your account. For each device that joined we also keep how it first signed in, such as by a link or a QR code, until you delete your account",
    "Which of your devices are online, when they connect and from which IP address",
    `What kind of device each one is and which browser, as a short name such as “iPhone · Chrome” made from its User-Agent; Droppen itself does not keep the User-Agent, though our hosting provider's edge logs (for up to ${PROVIDER_LOG_DAYS} days) and the web server in front of the Guangzhou relay do (see below)`,
    "What is said in a session, or typed and shown in a terminal",
    "The names of your devices, your files and their names",
    // Stored data is padded; live connections are not (as /security says).
    "What we store is padded to fixed sizes; live connections are not, so while our servers carry one they see its timing, its volume and the rhythm of typing in a terminal",
    `Last updated ${PRIVACY_UPDATED}`,
    // Deleting an account: what goes, and what is kept, for how long.
    "If you delete your account",
    "Deleting removes it from our live systems at once, and you cannot undo it.",
    "Your address also leaves the waitlist, if it was on it.",
    "For 7 days we keep a keyed hash of your e-mail address (never the address itself), and your account's and devices' random ids and public signing keys (which open nothing), so the same inbox cannot sign up again straight away and a returning device learns the account is gone.",
    `Copies in Railway's edge logs expire within ${PROVIDER_LOG_DAYS} days. Lines with your IP address in the logs of the web servers in front of the Tokyo and Guangzhou relays are not removed with your account (see below). Copies in database backups expire on our database provider's backup schedule.`,
    // A download: a count per download per day, and nothing about who.
    "If you download Droppen",
    "When you download Droppen from droppen.app, or run its install command, our servers add one to that day's count for that download: the macOS app, a Linux build or the install script.",
    "That number is all we keep: one count per download per day, which says nothing about who downloaded.",
    "For a download, our servers do not write your IP address to our database or our own logs, keep nothing else about your browser, and set no cookie. They hold it in memory to limit abuse: for a day at most, an hour for download counts.",
    `Our hosting provider's edge logs do record the IP address and User-Agent of each request, downloads included, for up to ${PROVIDER_LOG_DAYS} days (see below).`,
  ]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  assert.doesNotMatch(words, /in padded sizes|gone at once and for good|nobody, us included, can bring it back|internal plan|3650/);
  assert.doesNotMatch(words, /a matter of minutes/, "the ids are kept as long as the address's hash, not minutes");
  assert.equal(PRIVACY_UPDATED, "2027-01-01");
  assert.match(html, new RegExp(`<a href="mailto:${PRIVACY_EMAIL}"`));
  assert.equal(primaries(html), 0, "nothing to do here but read");
  const cn = text(drawPrivacy("zh-CN"));
  for (const line of [
    "我们保存什么，又看不到什么",
    "我们的服务器不会把你的 IP 地址写入数据库或自有日志",
    "最长不超过你最后一次加入后的 12 个月",
    "我们的服务器看得到",
    `Droppen 本身不保存 User-Agent，不过托管服务商的边缘日志（最长保留 ${PROVIDER_LOG_DAYS} 天）以及广州中继前面的网页服务器会记录它（见下文）`,
    "看不到",
    "如果你删除了账号",
    "在 7 天内保留",
    "东京和广州中继前面的网页服务器日志里含你 IP 地址的记录不会随账号一并删除（见下文）。",
    "如果你下载了 Droppen",
    "每项下载每天一个计数",
    "用于下载计数时最多一小时",
    "删除会立即把它从我们的在线系统中移除，且无法撤销",
  ]) assert.ok(cn.includes(line), `zh-CN missing: ${line}`);
  const tw = text(drawPrivacy("zh-TW"));
  for (const line of [
    `Droppen 本身不保存 User-Agent，不過託管服務商的邊緣日誌（最長保留 ${PROVIDER_LOG_DAYS} 天）以及廣州中繼前面的網頁伺服器會記錄它（見下文）`,
    "東京和廣州中繼前面的網頁伺服器日誌裡含你 IP 位址的紀錄不會隨帳號一併刪除（見下文）。",
  ]) assert.ok(tw.includes(line), `zh-TW missing: ${line}`);
  const ja = text(drawPrivacy("ja"));
  for (const line of [
    `Droppen 自体は User-Agent を保存しませんが、ホスティング事業者のエッジのログ（最長 ${PROVIDER_LOG_DAYS} 日間）および広州の中継の前段にあるウェブサーバーには記録されます。`,
    "東京と広州の中継の前段にあるウェブサーバーのログに含まれるあなたの IP アドレスの記録は、アカウント削除と一緒には消えません（下記参照）。",
  ]) assert.ok(ja.includes(line), `ja missing: ${line}`);
  for (const lng of ["zh-TW", "ja"]) assert.doesNotMatch(text(drawPrivacy(lng)), /What we keep|If you joined the waitlist|What our servers can see|If you delete your account|keyed hash|Our providers|How long we keep it|If you download Droppen|What we count|What we don't keep|for an hour at most|Alibaba Cloud \(Guangzhou|database provider's backup schedule/, lng);
});

test("the privacy notice names the providers that run parts of the service, where, and how long each kind of data stays", () => {
  const words = text(drawPrivacy("en"));
  for (const line of [
    "These services run parts of Droppen for us, or receive data when you use it. Like our servers, none of them holds a key to your end-to-end encrypted sessions. In a browser you also trust the page code, which Cloudflare builds and hosts for us: the security page explains the limits. Bark, if you set it up, gets its notifications unencrypted.",
    `Railway, in Singapore, hosts Droppen Hub and stores the encrypted pages of your sessions (backed by Tigris). Its edge logs record the IP address and User-Agent of each request to droppen.app, api.droppen.app and the relay it hosts, for up to ${PROVIDER_LOG_DAYS} days.`,
    "PlanetScale runs our database (Postgres), in Singapore.",
    "Droppen relays run on Railway (Singapore), Vultr (Tokyo) and Alibaba Cloud (Guangzhou, China). A relay sees both ends' IP addresses, your browser's User-Agent, your account's and devices' random ids, and the size and timing of what it carries, never the content. Signed-in devices and browsers regularly time their connection to every listed relay, so your IP address reaches all three, not only the one carrying your session; a device not signed in to an account does not contact them. The web server in front of the Tokyo relay keeps no access log. The one in front of the Guangzhou relay does, with the IP address and User-Agent of each connection. When a connection fails, either may also record its IP address in an error log; Tokyo's is kept for about two weeks.",
    "Cloudflare hosts www.droppen.app and my.droppen.app (seeing each request's IP address and User-Agent), runs our DNS, sends and routes our e-mail, and runs one of the STUN servers for direct connections (Google runs the other: a STUN server sees your device's public IP address).",
    "GitHub hosts the files you download: the download buttons and the install script fetch them from GitHub, which sees your IP address and User-Agent. The Mac app and the AppImage also check GitHub for updates.",
    "Browser notifications go from your own device straight to your browser's push service (Apple, Google, Microsoft or Mozilla), encrypted for that browser. If you set up Bark, they also go to Bark's server, which can read them. Neither passes through our servers.",
    // The retention of each public plan, as the hub's plans have it (`lib/hub/plan.ts`).
    `The encrypted copies of your sessions: the last ${PLAN_TABLE.free!.retentionDays} days on Free and ${PLAN_TABLE.pro!.retentionDays} on Pro. Each copy holds recent sessions started through Droppen (including command output and any file contents or diffs shown in them), the session list and device status (such as its name, system and versions, some settings, and your AI accounts' names, e-mail addresses and quotas); interactive terminals are end-to-end encrypted too, but no copy of them is kept. Droppen has no key to open these copies, and there is currently no switch to turn this off: if you do not want a device's sessions copied, do not add it to an account. To stop, open Settings → Access → Droppen → Disconnect this device on that device, where you can also delete its encrypted copy on Droppen Hub. Your account's plan page shows the number that applies to you. A device offline for longer than that has its copy deleted.`,
    "When you show a QR code that lets a phone join, we keep a record of it: a keyed digest of the value made from the code's secret, which of your devices showed it, the times, and the id of the device that registered with it. It holds no secret, IP address or browser information, is deleted automatically 2 days after the code runs out, and goes with your account if you delete that. If that device joins your account, its own record keeps that it first signed in by a QR code until you delete your account, even after you remove the device.",
    `An account whose e-mail address was never verified, and that never added a device, is deleted after ${UNVERIFIED_ACCOUNT_DAYS} days.`,
  ]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  assert.deepEqual([PLAN_TABLE.free!.retentionDays, PLAN_TABLE.pro!.retentionDays, PROVIDER_LOG_DAYS, UNVERIFIED_ACCOUNT_DAYS], [7, 30, 30, 7]);
  // The STUN servers are the ones the direct path asks (`lib/transport/p2p.ts`).
  const p2p = readFileSync(new URL("../src/lib/transport/p2p.ts", import.meta.url), "utf8");
  assert.match(p2p, /STUN_SERVERS[^\n]*stun\.cloudflare\.com[^\n]*stun\.l\.google\.com/);
  const cn = text(drawPrivacy("zh-CN"));
  for (const line of ["服务商与保存期限", "Railway（位于新加坡）托管 Droppen Hub", "以及它所托管中继", "PlanetScale 替我们运行数据库（Postgres），位于新加坡", "阿里云（中国广州）", "定时测试与名单中每台中继的连接速度", "东京中继前面的网页服务器不保留访问日志。广州中继前面的网页服务器会保留访问日志，记录每次连接的 IP 地址和 User-Agent。连接失败时，两台都可能把这次连接的 IP 地址记进错误日志，其中东京这台的保留约两周。", "也会向 GitHub 检查更新", "Bark 服务器", "免费版保存最近 7 天，Pro 保存 30 天", "会在 7 天后删除"]) assert.ok(cn.includes(line), `zh-CN missing: ${line}`);
  const tw = text(drawPrivacy("zh-TW"));
  assert.ok(tw.includes("東京中繼前面的網頁伺服器不保留存取日誌。廣州中繼前面的網頁伺服器會保留存取日誌，記錄每次連線的 IP 位址和 User-Agent。連線失敗時，兩台都可能把這次連線的 IP 位址記進錯誤日誌，其中東京這台的保留約兩週。"), "zh-TW missing relay log sentences");
  const ja = text(drawPrivacy("ja"));
  assert.ok(ja.includes("東京の中継の前段にあるウェブサーバーはアクセスログを残しません。広州の中継の前段にあるウェブサーバーはアクセスログを残し、各接続の IP アドレスと User-Agent を記録します。接続に失敗したときは、いずれもその IP アドレスをエラーログに記録することがあり、東京のものは約 2 週間保管されます。"), "ja missing relay log sentences");
  for (const lng of ["en", "zh-CN", "zh-TW", "ja"] as const) {
    assert.doesNotMatch(
      text(drawPrivacy(lng)),
      /Tokyo and Guangzhou relays keep no access log|东京和广州中继前面的网页服务器不保留访问日志|東京和廣州中繼前面的網頁伺服器不保留存取日誌|東京と広州の中継の前段にあるウェブサーバーはアクセスログを残しません/,
      `${lng}: must not claim both Tokyo and Guangzhou keep no access log`,
    );
  }
});
