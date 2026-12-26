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
import PrivacyPage, { PRIVACY_UPDATED, UNVERIFIED_ACCOUNT_DAYS } from "../src/features/landing/privacy.js";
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
    "端到端加密：我们无法读取你的会话、代码和终端",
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
    "It is just as safe on every plan",
  ]) {
    assert.ok(words.includes(line), `missing: ${line}`);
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
    for (const words of [text(draw(lng)), text(drawPrivacy(lng))]) {
      // A relay is Droppen's own, never named here; the privacy notice's "e-mail relay service" is the mail's.
      assert.doesNotMatch(words, /(?<!e-mail )\brelays?\b|hosts\.max|devices\.max|entitlement|中继|中繼|中継|机器|機器|电脑|電腦|マシン|コンピュータ|\bmachines?\b|\bcomputers?\b/i, lng);
      // Never a lower-case "hub": Droppen Hub is a name.
      assert.doesNotMatch(words, /(?<![A-Za-z])hub(?![A-Za-z])/, `${lng}: lower-case hub`);
    }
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
    "Not your IP address, nor anything else about your browser; our hosting provider's edge logs do record your IP address and User-Agent (see below).",
    // In memory only, per address and per network, for a day at most (the hub's and the relays' limits forget every key by then).
    "To stop abuse, our servers count requests per address and per network in memory, for a day at most.",
    "never more than 12 months after you last joined: older entries are deleted automatically.",
    `To be taken off, write to ${PRIVACY_EMAIL} from that address and we will delete it.`,
    "Your sessions and terminals are encrypted on your devices, and only your devices hold the keys.",
    "Which of your devices are online, when they connect and from which IP address",
    "What kind of device each one is and which browser, as a short name such as “iPhone · Chrome” made from its User-Agent; our servers do not keep the User-Agent itself, though our hosting provider's edge logs do (see below)",
    "What is said in a session, or typed and shown in a terminal",
    "The names of your devices, your files and their names",
    // Stored data is padded; live connections are not (as /security says).
    "What we store is padded to fixed sizes; live connections are not, so while our servers carry one they see its timing, its volume and the rhythm of typing in a terminal",
    `Last updated ${PRIVACY_UPDATED}`,
    // Deleting an account: what goes, and what is kept, for how long.
    "If you delete your account",
    "It is gone at once and for good: nobody, us included, can bring it back.",
    "Your address also leaves the waitlist, if it was on it.",
    "A keyed hash of your e-mail address, never the address itself, for 7 days, so the same inbox cannot sign up again straight away. How long is a setting of Droppen Hub: 7 days on droppen.app.",
    "For the same 7 days, your account's and your devices' random ids and your devices' public keys, which open nothing",
    // A download: a count per download per day, and nothing about who.
    "If you download Droppen",
    "When you download Droppen from droppen.app, or run its install command, our servers add one to that day's count for that download: the macOS app, a Linux build or the install script.",
    "That number is all we keep: one count per download per day, which says nothing about who downloaded.",
    "Not your IP address, nor anything else about your browser, and no cookie. To keep one source from inflating the counts, our servers hold the address and the network a download came from in memory, for an hour at most, and write them nowhere.",
    "Our hosting provider's edge logs do record the IP address and User-Agent of every request, downloads included (see below).",
  ]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  assert.doesNotMatch(words, /in padded sizes/);
  assert.doesNotMatch(words, /a matter of minutes/, "the ids are kept as long as the address's hash, not minutes");
  assert.equal(PRIVACY_UPDATED, "2026-10-28");
  assert.match(html, new RegExp(`<a href="mailto:${PRIVACY_EMAIL}"`));
  assert.equal(primaries(html), 0, "nothing to do here but read");
  const cn = text(drawPrivacy("zh-CN"));
  for (const line of ["我们保存什么，又看不到什么", "不保存你的 IP 地址", "最长不超过你最后一次加入后的 12 个月", "我们的服务器看得到", "看不到", "如果你删除了账号", "保留 7 天", "如果你下载了 Droppen", "每项下载每天一个计数", "最多一小时，不写到任何地方", "按地址和网络计数请求，最多保留一天"]) assert.ok(cn.includes(line), `zh-CN missing: ${line}`);
  for (const lng of ["zh-TW", "ja"]) assert.doesNotMatch(text(drawPrivacy(lng)), /What we keep|If you joined the waitlist|What our servers can see|If you delete your account|A keyed hash|Our providers|How long we keep it|If you download Droppen|What we count|What we don't keep|for an hour at most/, lng);
});

test("the privacy notice names the providers that run parts of the service, where, and how long each kind of data stays", () => {
  const words = text(drawPrivacy("en"));
  for (const line of [
    "Like our servers, none of them can read what is end-to-end encrypted.",
    "Railway, in Singapore, runs our servers. Its edge logs record the IP address and User-Agent of every request to droppen.app",
    "PlanetScale runs our database (Postgres), in Singapore.",
    "Tigris stores the encrypted pages of your sessions.",
    "Cloudflare runs our DNS and routes mail to our addresses. It also runs one of the STUN servers for direct connections (Google runs the other)",
    "An e-mail relay service we operate sends our e-mail, such as the verification mail, to your address.",
    "Copies in our backups and logs expire within 30 days.",
    // The retention of each plan, as the hub's plans have it (`lib/hub/plan.ts`, held to them by the hub's tests).
    `The encrypted copies of your sessions: the last ${PLAN_TABLE.free!.retentionDays} days on Free, ${PLAN_TABLE.pro!.retentionDays} on Pro, and ${PLAN_TABLE.internal!.retentionDays} on the internal plan, which is not for sale.`,
    `An account whose e-mail address was never verified, and that never added a device, is deleted after ${UNVERIFIED_ACCOUNT_DAYS} days.`,
  ]) {
    assert.ok(words.includes(line), `missing: ${line}`);
  }
  assert.deepEqual([PLAN_TABLE.free!.retentionDays, PLAN_TABLE.pro!.retentionDays, PLAN_TABLE.internal!.retentionDays, UNVERIFIED_ACCOUNT_DAYS], [7, 30, 3650, 7]);
  // The STUN servers are the ones the direct path asks (`lib/transport/p2p.ts`).
  const p2p = readFileSync(new URL("../src/lib/transport/p2p.ts", import.meta.url), "utf8");
  assert.match(p2p, /STUN_SERVERS[^\n]*stun\.cloudflare\.com[^\n]*stun\.l\.google\.com/);
  const cn = text(drawPrivacy("zh-CN"));
  for (const line of ["服务商与保存期限", "Railway（位于新加坡）托管我们的服务器", "免费版保存最近 7 天，Pro 保存 30 天", "会在 7 天后删除"]) assert.ok(cn.includes(line), `zh-CN missing: ${line}`);
});
