// Server-rendered security-page content, navigation, translation, and link contracts.
import * as React from "react";
import assert from "node:assert/strict";
import { readFileSync, statSync } from "node:fs";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { landingBundles } from "../src/features/landing/copy.js";
import DownloadPage from "../src/features/landing/download.js";
import LandingPage from "../src/features/landing/landing.js";
import PricingPage from "../src/features/landing/pricing.js";
import PrivacyPage from "../src/features/landing/privacy.js";
import { bootRoute, frontPage, isAuthPath, isFrontPath, publicPage, SECURITY_PATH } from "../src/features/landing/route.js";
import SecurityPage, { linked, RENEWAL_PARTS, SECURITY_EMAIL, SECURITY_SECTIONS, SECURITY_UPDATED } from "../src/features/landing/security/security.js";
import { buildCommit, repoHref } from "../src/features/landing/security/repo-link.js";
import { securityBundles } from "../src/features/landing/security/security-copy.js";
import { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } from "../src/i18n/cloud-devices.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { makeI18n } from "./render.js";

const app = { "zh-CN": { ...cloudDevicesZhCN, ...zhCN }, "zh-TW": { ...cloudDevicesZhTW, ...zhTW }, ja: { ...cloudDevicesJa, ...ja } };
const LANGS = ["zh-CN", "zh-TW", "ja"] as const;
const i18n = makeI18n({
  lng: "en",
  resources: {
    en: { translation: {} },
    // As the page adds them: the landing tables first, then its own; the app's wording wins where both have a key.
    ...Object.fromEntries(LANGS.map((lng) => [lng, { translation: { ...securityBundles[lng], ...landingBundles[lng], ...app[lng] } }]))
  },
  keySeparator: false,
  nsSeparator: false
});

// The page reads `#…` off the address once mounted; the static render never does.
Object.assign(globalThis, { location: { search: "", pathname: SECURITY_PATH, origin: "https://droppen.app", hash: "" } });

function render(element: React.ReactElement, lng: string): string {
  void i18n.changeLanguage(lng);
  return renderToStaticMarkup(<I18nextProvider i18n={i18n}>{element}</I18nextProvider>);
}
const draw = (lng: string, signedIn = false) => render(<SecurityPage signedIn={signedIn} />, lng);

// A key term's `<strong>` and a link sit inside their sentence: no space for them.
const text = (html: string) =>
  html
    .replace(/<\/?(?:strong|a)\b[^>]*>/g, "")
    // A word that explains itself (`withConcepts`) is part of its sentence.
    .replace(/<span role="button"[^>]*data-concept="[^"]*"[^>]*>([^<]*)<\/span>/g, "$1")
    .replace(/<[^>]+>/g, " ")
    .replace(/&#x27;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/\s+/g, " ");

/** Every `t("…")` key in the page's source. */
function pageKeys(): string[] {
  const files = ["security.tsx", "threats-section.tsx"];
  const source = files.map((file) => readFileSync(new URL(`../src/features/landing/security/${file}`, import.meta.url), "utf8")).join("\n");
  return [...new Set([...source.matchAll(/\bt\(\s*"((?:[^"\\]|\\.)*)"/g)].map((m) => JSON.parse(`"${m[1]}"`) as string))];
}

test("`/security` is a public page of its own, signed in or not", () => {
  for (const path of [SECURITY_PATH, `${SECURITY_PATH}/`]) {
    assert.equal(publicPage(path), "security");
    assert.equal(frontPage(path), "security");
    assert.deepEqual(bootRoute(path, false), { show: "security" });
    assert.deepEqual(bootRoute(path, true), { show: "security" });
    assert.ok(isFrontPath(path) && !isAuthPath(path));
  }
  assert.match(draw("en"), /data-testid="security"/);
  // Signed in: the way back into the app instead of sign-in.
  assert.match(draw("en", true), /aria-label="Open app"/);
});

test("every public page links it: the footer everywhere, the landing page's security section and the privacy notice", () => {
  const pages = {
    landing: <LandingPage />,
    download: <DownloadPage availability={{ app: true, linux: true }} hints={{ userAgent: "" }} />,
    pricing: <PricingPage api={{ joinWaitlist: async () => undefined }} />,
    privacy: <PrivacyPage />,
    security: <SecurityPage />,
  };
  for (const [name, element] of Object.entries(pages)) {
    assert.match(render(element, "en"), /<a href="\/security"[^>]*data-testid="footer-security"[^>]*>[\s\S]*?<span[^>]*>Security<\/span><\/a>/, `${name}: the footer`);
  }
  assert.match(render(<LandingPage />, "en"), /<a href="\/security"[^>]*data-testid="landing-security"[^>]*>End-to-end encrypted<\/a>/);
  assert.match(render(<PrivacyPage />, "en"), /<a href="\/security"[^>]*data-testid="privacy-security"[^>]*>How the encryption works, in detail<\/a>/);
  assert.match(render(<PrivacyPage />, "zh-CN"), /data-testid="privacy-security"[^>]*>加密是怎么做的：详细说明<\/a>/);
  // On its own page the footer link says where you are.
  assert.match(draw("en"), /data-testid="footer-security"/);
});

test("the sections come in order, each with an anchor the table of contents links; the renewal's parts have their own", () => {
  const html = draw("en");
  let at = 0;
  for (const id of SECURITY_SECTIONS) {
    const found = html.indexOf(`id="${id}"`);
    assert.ok(found > at, `section ${id} after the one before`);
    at = found;
  }
  const contents = html.slice(html.indexOf('data-testid="security-contents"'), html.indexOf('id="overview"'));
  assert.deepEqual([...contents.matchAll(/href="#([a-z-]+)"/g)].map((m) => m[1]), [...SECURITY_SECTIONS]);
  // Below xl the same contents open as a sheet from the sticky bar.
  assert.match(html, /data-testid="security-toc-trigger"/);
  const renewal = html.slice(html.indexOf('id="renewal"'), html.indexOf('id="threats"'));
  for (const id of RENEWAL_PARTS) assert.match(renewal, new RegExp(`id="${id}"`), id);
  assert.equal(RENEWAL_PARTS.length, 7);
  // Each heading a reader can find: numbered 01–08 in the contents and on the sections.
  const words = text(html);
  for (const [i, title] of ["Overview", "The device chain", "Keys", "Channels and relays", "Offline copies", "Identity renewal", "Threat model", "Verify it yourself"].entries()) {
    assert.ok(words.includes(`0${i + 1} · ${title}`), `section label: ${title}`);
  }
  assert.ok(words.includes(`Last updated ${SECURITY_UPDATED}`));
});

test("every string on the page is translated into zh-CN, zh-TW and ja, and the three tables say the same things", () => {
  const keys = pageKeys();
  assert.ok(keys.length > 200);
  for (const lng of LANGS) {
    const table = { ...securityBundles[lng], ...landingBundles[lng], ...app[lng] };
    assert.deepEqual(
      keys.filter((k) => !(k in table)),
      [],
      `${lng} is missing translations`,
    );
  }
  assert.deepEqual(Object.keys(securityBundles["zh-TW"]).sort(), Object.keys(securityBundles["zh-CN"]).sort());
  assert.deepEqual(Object.keys(securityBundles.ja).sort(), Object.keys(securityBundles["zh-CN"]).sort());
  // Nothing in the tables that the page does not say.
  assert.deepEqual(
    Object.keys(securityBundles["zh-CN"]).filter((k) => !keys.includes(k)),
    [],
  );
});

test("the page reads in each language, with nothing left in English but the code it quotes", () => {
  const lines = {
    en: ["How Droppen's end-to-end encryption works.", "Your devices hold the keys. Our servers carry ciphertext.", "One signed list decides who is in your account.", "Renewing the identity key of a device that runs AI.", "Don't take our word for it."],
    "zh-CN": ["Droppen 端到端加密的工作原理", "钥匙由你的设备持有，我们的服务器只经手密文。", "哪些设备属于你的账户，由一份签名名单决定。", "更换可运行 AI 的设备的身份密钥。", "请自行核实我们的说法。", "测试中"],
    "zh-TW": ["Droppen 端對端加密的運作原理", "金鑰由你的裝置持有，我們的伺服器只經手密文。", "更換可執行 AI 的裝置的身分金鑰。", "測試中"],
    ja: ["Droppen のエンドツーエンド暗号化のしくみ。", "鍵はあなたのデバイスに。私たちのサーバーは暗号文を運ぶだけ。", "AI を実行できるデバイスの ID 鍵を更新する。", "テスト中"],
  };
  for (const [lng, want] of Object.entries(lines)) {
    const words = text(draw(lng));
    for (const line of want) assert.ok(words.includes(line), `${lng} missing: ${line}`);
  }
  for (const lng of LANGS) {
    const words = text(draw(lng));
    assert.doesNotMatch(words, /Your devices hold the keys|What it never sees|In testing|Threat model|Verify it yourself|Report a vulnerability|devices? that runs? AI/, lng);
  }
});

test("only what ships is described as live: the renewal is in testing, a passkey letting a device in on its own not live; the source is where it says", () => {
  for (const lng of ["en", ...LANGS]) {
    const html = draw(lng);
    // The renewal's head carries the chip, in the reader's language.
    const head = html.slice(html.indexOf('id="renewal"'), html.indexOf('id="renewal-why"'));
    const chip = { en: "In testing", "zh-CN": "测试中", "zh-TW": "測試中", ja: "テスト中" }[lng]!;
    assert.ok(text(head).includes(chip), `${lng}: the renewal is marked`);
    // So does its line in the table of contents.
    const contents = html.slice(html.indexOf('data-testid="security-contents"'), html.indexOf('id="overview"'));
    assert.ok(text(contents).includes(chip), `${lng}: the contents mark it too`);
  }
  const page = draw("en");
  const words = text(page);
  // Switched on at droppen.app, in testing, and what its test there showed; never called stable, nor "not live" any more.
  const renewal = text(page.slice(page.indexOf('id="renewal"'), page.indexOf('id="renewal-why"')));
  assert.ok(renewal.includes("Switched on at droppen.app since 2026-10-23 (Hub), in early testing; parts of it may still change. Droppen 0.2.127 includes both the web app's side and the side of the device that runs AI."));
  assert.ok(renewal.includes("A test on droppen.app on 2026-10-23 (Hub) showed:"));
  // What is the Hub's and the service's, not this repository's, says so (the sources section says what the mark means).
  assert.ok(words.includes("Droppen Hub is not open source, and lines that rest on its own behaviour or policy, or on test results on droppen.app, are marked (Hub)."));
  for (const marked of ["sign-in session a password does (Hub)", "any sign-in that does not voids the staging (Hub)", "Your account (Hub)", "every request and connection (Hub)"]) {
    assert.ok(words.includes(marked), marked);
  }
  for (const seen of ["the window was 2 minutes", "was revoked, on relays that can revoke one role's tickets alone; its ticket for running AI stayed valid until the entry was stored", "an entry written before the window was over was refused", "an automatic renewal and one confirmed with the code on the device both went through"]) {
    assert.ok(renewal.includes(seen), seen);
  }
  assert.doesNotMatch(words, /\bstable\b|Not switched on|not live yet, will|renewal in place is not live/i);
  assert.ok(words.includes("In testing: renewing the identity key of a device that runs AI in place"));
  assert.ok(words.includes("Not live: a passkey letting a new device in without a full device's approval"));
  // What has shipped: a passkey's slot lets a new browser ask; a full device approves it by pairing.
  assert.ok(words.includes("It gets no key until a full device pairs with it, by its 8-digit code or QR code, and approves exactly the keys on its screen"));
  // On by default only for a passkey added on a full device (with PRF); the sign-up passkey only once switched on.
  assert.ok(words.includes("when you add one on a full device it does, unless you untick that (it needs a passkey that supports PRF); the passkey you signed up with does only once you switch it on"));
  assert.ok(words.includes("no app writes such a slot"));
  assert.ok(words.includes("A record of changes to how you sign in (which change, from which device, and the passkey's name)"));
  assert.ok(words.includes("and when a sign-in link was used."));
  assert.ok(words.includes("For a sign-in link or a QR code that lets a phone join"));
  assert.ok(words.includes("A passkey holds no encryption key and unlocks none: a slot only lets a device ask."));
  // No e-mail recovery, password reset or start-over exists.
  assert.doesNotMatch(words, /e-mail recovery|gets you back into the account|password reset/i);
  assert.ok(words.includes("starting the account over is not offered yet"));
  assert.ok(words.includes("their source code is at github.com/getdroppen/droppen. Droppen Hub is not open source."));
  assert.doesNotMatch(words, /will be published|available on request|until the repository is public/i);
  assert.ok(words.includes("Internal security reviews only; no external audit yet."));
  assert.ok(words.includes("A device you already have can show a QR code for your phone's camera."));
  assert.ok(words.includes("Anyone else who scans it while it works sees your e-mail address and, if they join with it before you do, your account (such as its plan and recent changes to how you sign in) and its list of devices until you turn them away, or for about a day if you do nothing."));
  assert.ok(words.includes("A link sent by e-mail signs in the same way, for whoever forgot the password (Hub)"));
  assert.ok(words.includes("A browser that signed in and is still waiting for confirmation can see your account and its list of devices for about a day before the unconfirmed registration expires (Hub), but sees no session."));
  assert.ok(words.includes("Signing in alone opens no session in a new browser."));
  assert.ok(words.includes("A stolen password, passkey or mailbox"));
  assert.ok(words.includes("Without such a browser: read or delete data"));
  assert.ok(words.includes("Stolen recovery words, and your password, a passkey or your mailbox"));
  assert.ok(words.includes("interactive terminals are end-to-end encrypted too, but no copy of them is kept."));
  assert.ok(words.includes("There is currently no switch to turn this off: if you do not want a device's sessions copied, do not add it to an account. To stop, open Settings → Access → Droppen → Disconnect this device on that device, where you can also delete its encrypted copy on Droppen Hub."));
  assert.match(words, /Droppen is in beta\. Its encryption design has had internal security reviews, not an external audit\./);
  for (const claim of [/unhackable/i, /zero risk/i, /\baudited\b/i, /military[- ]grade/i, /100% secure/i, /is open[- ]source/i, /are open[- ]source/i]) assert.doesNotMatch(words, claim);
});

test("every localized beta caveat says there has been no external audit", () => {
  for (const [lng, caveat] of [
    ["zh-CN", /内部安全评审，还没有做过外部审计/],
    ["zh-TW", /內部安全審查，還沒有做過外部稽核/],
    ["ja", /社内のセキュリティレビューを受けていますが、外部監査はまだです/],
  ] as const) {
    assert.match(text(draw(lng)), caveat, lng);
  }
});

test("the web-delivery gap is said plainly: a modified page can do anything the browser can, and export its keys", () => {
  const words = text(draw("en"));
  assert.ok(words.includes("WebCrypto's non-extractable keys do not stop code on the same origin"));
  assert.ok(words.includes("Served to you once, a modified page can do anything this browser can: read all history"));
  assert.ok(words.includes("export this browser's private keys and user keys"));
  // The Hub's own row says it serves the page, installer and download links, and its Cannot list holds only through the protocol.
  assert.ok(words.includes("Cloudflare builds and hosts the web app at my.droppen.app and the public site at www.droppen.app from this repository's main branch on GitHub."));
  assert.ok(words.includes("Serve a modified page on droppen.app itself, or through our GitHub or Cloudflare accounts, which build and host my.droppen.app"));
  assert.ok(words.includes("Serve a modified installer (droppen.app/install.sh comes from the Hub"));
  assert.ok(words.includes("Point a download button at another file (the buttons go through droppen.app/dl/…"));
  assert.ok(words.includes("Publish a signed release or update of their own, if they also control our GitHub account and its release keys"));
  assert.ok(words.includes("Through the protocol alone: decrypt content"));
  assert.ok(words.includes("change an installed desktop app or its updates from Droppen Hub (the Mac app and the AppImage take updates from GitHub and check them against a key built into the app)"));
  assert.ok(words.includes("Cloudflare builds my.droppen.app and www.droppen.app from this repository's main branch on GitHub and hosts them (docs/web-deploy.md)."));
  assert.ok(words.includes("not from a page changed at Cloudflare, GitHub or Droppen Hub, or by anyone with access to our accounts there, us included"));
  assert.ok(words.includes("api.droppen.app is the canonical address devices that run AI and relays connect to; droppen.app is the Hub's own address, still answers older installs"));
  assert.ok(words.includes("Installing without trusting Droppen Hub: droppen.app/install.sh comes from the Hub"));
  assert.ok(words.includes("This trusts GitHub, Sigstore and this repository's release workflow instead."));
  assert.ok(words.includes("use the desktop app, signed with Apple's Developer ID and notarised on macOS (attested releases on Linux), or the local web app that the droppen program serves from its own binary: neither loads code from Droppen Hub or Cloudflare"));
  // The 7-day control bound and its documented limit.
  assert.ok(words.includes("if the Hub also freezes every other full device on that same head, they keep vouching for it, and a removed device keeps control until one of them notices it is frozen"));
  assert.ok(words.includes("and longer if it also freezes every other full device on the same head until one of them notices"));
  // Overview diagram states the relay forwards ciphertext only (not "keeps nothing").
  for (const [lng, want] of [
    ["en", "forwards ciphertext only"],
    ["zh-CN", "只转发密文"],
    ["zh-TW", "只轉送密文"],
    ["ja", "暗号文を中継するだけ"],
  ] as const) {
    const rendered = text(draw(lng));
    assert.ok(rendered.includes(want), `${lng}: overview relay card missing ${want}`);
    assert.doesNotMatch(rendered, /copies frames, keeps nothing|只转发帧，不留存任何内容|只轉送幀，不留存任何內容|中継するだけ、何も残さない/, `${lng}: stale overview relay wording`);
  }
  // §4.3 names the three relay locations, explains probing to all listed relays, and notes Guangzhou access logs.
  assert.ok(words.includes("Droppen runs three relays: on Railway (Singapore), Vultr (Tokyo) and Alibaba Cloud (Guangzhou, China). Signed-in devices and browsers regularly time their connection to every listed relay, so your IP address reaches all three, not only the one carrying your channel. Which relay carries it changes nothing about who can read it: a relay holds no key to your data. The web server in front of the Guangzhou relay logs the IP address and User-Agent of each connection; the privacy notice has the details."));
  assert.ok(words.includes("Random account and device ids, both ends' IP addresses, and your browser's User-Agent."));
  assert.ok(text(draw("zh-CN")).includes("Droppen 运行三台中继，分别位于 Railway（新加坡）、Vultr（东京）和阿里云（中国广州）"));
  assert.ok(text(draw("zh-CN")).includes("广州中继前面的网页服务器会记录每次连接的 IP 地址和 User-Agent，详情见隐私说明。"));
  assert.ok(text(draw("zh-TW")).includes("廣州中繼前面的網頁伺服器會記錄每次連線的 IP 位址和 User-Agent，詳情見隱私權聲明。"));
  assert.ok(text(draw("ja")).includes("広州の中継の前段にあるウェブサーバーは各接続の IP アドレスと User-Agent を記録します。詳しくは「プライバシーについて」をご覧ください。"));
});

test("the labels it quotes are the protocol's own, and it names no Hub setting or private path", () => {
  const html = draw("en");
  const words = text(html);
  for (const label of ["rh/v1 chain-entry", "rh/v1 chain-attest", "rh/v1 stream-head", "rh/v1 stream-manifest", "rh/v1 host-rotate", "rh/v1 rotate-ack", "rh/v1 seal-auth", "rh/v1 key-commit", "Noise_IK_25519_AESGCM_SHA256"]) {
    assert.ok(words.includes(label), label);
  }
  // The same labels the Rust code signs under.
  const sig = readFileSync(new URL("../../crates/droppen-proto/src/sig.rs", import.meta.url), "utf8");
  for (const m of words.matchAll(/rh\/v1 ([a-z-]+)(?= ·| rh\/v1|$)/g)) assert.ok(sig.includes(`b"rh/v1 ${m[1]}\\0"`), `sig.rs signs under rh/v1 ${m[1]}`);
  // No Hub setting and no path into the Hub's code (spelled so the open-boundary check does not take the test for one).
  assert.doesNotMatch(html, /(?:DROPPEN|RH)_HUB_|rh[-_]hub/);
});

test("every cross-reference is a link to an anchor on the page, in every language", () => {
  for (const lng of ["en", ...LANGS]) {
    const html = draw(lng);
    assert.doesNotMatch(html, /\[\[|\]\]/, `${lng}: an unrendered reference`);
    const targets = [...html.matchAll(/<a href="#([a-z0-9-]+)"/g)].map((m) => m[1]!);
    assert.ok(targets.length > 15, lng);
    for (const id of targets) assert.match(html, new RegExp(`id="${id}"`), `${lng}: #${id}`);
  }
});

/** Block elements opened inside phrasing-only ones (a `<ul>` in a `<p>`, a `<p>` in a `<span>`): invalid HTML, which a browser re-parents, so hydration would not match. */
function misnested(html: string): string[] {
  const phrasing = new Set(["p", "span", "a", "strong", "em", "code", "label", "button", "h1", "h2", "h3"]);
  const block = new Set(["div", "p", "ul", "ol", "li", "dl", "dt", "dd", "nav", "section", "main", "header", "footer", "h1", "h2", "h3", "table"]);
  const open: string[] = [];
  const bad: string[] = [];
  for (const [, closing, tag, self] of html.matchAll(/<(\/?)([a-z][a-z0-9-]*)\b[^>]*?(\/?)>/g)) {
    if (closing) {
      const at = open.lastIndexOf(tag!);
      if (at >= 0) open.length = at;
      continue;
    }
    if (self || tag === "br" || tag === "img" || tag === "input" || tag === "hr") continue;
    if (block.has(tag!)) {
      const inside = [...open].reverse().find((t) => phrasing.has(t));
      if (inside) bad.push(`<${tag}> in <${inside}>`);
    }
    open.push(tag!);
  }
  return bad;
}

/** A translated line's shape: its lines, list items, key terms and links. */
const shape = (line: string) => ({
  lines: line.split("\n").length,
  items: (line.match(/(?:^|\n)- /g) ?? []).length,
  bold: (line.match(/\*\*/g) ?? []).length / 2,
  links: (line.match(/\[\[/g) ?? []).length,
});

test("the markup: key terms bold, a reason after a term muted, list items in a real list after their lead-in", () => {
  const html = renderToStaticMarkup(<div>{linked("Lead with **a term** and [[a link|t2-6]]:\n- **one** (why, see [[2.6|t2-6]])\n- **二**（理由（内））\n- three\nA closing line.")}</div>);
  assert.match(html, /<p>Lead with <strong[^>]*>a term<\/strong> and <a href="#t2-6"[^>]*>a link<\/a>:<\/p><ul/);
  assert.equal((html.match(/<li\b/g) ?? []).length, 3);
  for (const term of ["one", "二"]) assert.match(html, new RegExp(`<strong[^>]*>${term}</strong>`));
  assert.match(html, /<span[^>]*>\(why, see <a href="#t2-6"[^>]*>2\.6<\/a>\)<\/span>/);
  assert.match(html, /（理由（内））/);
  assert.match(html, /<\/ul><p>A closing line\.<\/p>/);
  assert.match(renderToStaticMarkup(<p>{linked("A **term** here.")}</p>), /^<p>A <strong[^>]*>term<\/strong> here\.<\/p>$/);
  assert.equal(linked("Plain words (and a parenthesis)."), "Plain words (and a parenthesis).");
});

test("enumerations render as lists and key terms in bold: the Hub's Cannot cell, in en and zh-CN", () => {
  const cases = [
    { lng: "en", lead: "Through the protocol alone:", first: "decrypt content", term: "forge commands", why: " (only devices on the chain are admitted, and the first message asks for nothing)" },
    { lng: "zh-CN", lead: "仅凭协议本身，它无法：", first: "解密内容", term: "伪造命令", why: "（只准入链上的设备，且首个消息不提出任何请求）" },
  ];
  for (const { lng, lead, first, term, why } of cases) {
    const html = draw(lng);
    const at = html.indexOf(`<p>${lead}</p><ul`);
    assert.ok(at > 0, `${lng}: the lead-in, then a list`);
    // The whole of a table cell, which is a block, not a span: its (narrow-screen) head, then the lead-in and the list.
    assert.match(html.slice(html.lastIndexOf('<div role="cell"', at), at), /^<div role="cell"[^>]*><span[^>]*>[^<]+<\/span><div class="flex flex-col gap-1\.5">$/, lng);
    const list = html.slice(at, html.indexOf("</ul>", at));
    assert.equal(list.match(/<li\b/g)?.length, 7, `${lng}: seven items`);
    assert.match(list, new RegExp(`<li[^>]*><span[^>]*></span><span[^>]*><strong[^>]*>${first}</strong></span></li>`), `${lng}: ${first}`);
    const reason = why.trimStart();
    assert.ok(list.includes(`>${term}</strong>${why.startsWith(" ") ? " " : ""}<span class="font-normal text-muted">${reason}</span>`), `${lng}: ${term}, its reason muted`);
  }
});

test("the markup is all rendered in every language, as valid HTML", () => {
  for (const lng of ["en", ...LANGS]) {
    const html = draw(lng);
    assert.doesNotMatch(html, /\*\*/, `${lng}: an unrendered **`);
    assert.doesNotMatch(html, /\[\[|\]\]/, `${lng}: an unrendered reference`);
    assert.doesNotMatch(html, /\n- |>- /, `${lng}: an unrendered list item`);
    assert.deepEqual(misnested(html), [], `${lng}: a block inside a <p> or a <span>`);
    // Lists and bold terms are there in this language too.
    assert.ok((html.match(/<strong\b/g) ?? []).length > 100, `${lng}: key terms`);
    assert.ok((html.match(/<ul\b/g) ?? []).length > 25, `${lng}: lists`);
  }
});

test("every translation has its English line's shape: the same lines, list items, key terms and links", () => {
  const keys = pageKeys();
  assert.ok(keys.filter((k) => k.includes("\n- ") || k.startsWith("- ")).length >= 25);
  assert.ok(keys.filter((k) => k.includes("**")).length >= 100);
  for (const lng of LANGS) {
    for (const key of keys) {
      const line = securityBundles[lng][key];
      if (line !== undefined) assert.deepEqual(shape(line), shape(key), `${lng}: ${key.slice(0, 80)}`);
    }
  }
});

const REPO = "https://github.com/getdroppen/droppen";

test("every repository path on the page links to it on GitHub, at `main` until the served build names its commit; the repository's name links to the repository", () => {
  // Which commit a `/.well-known/droppen-build` answer names, and where a path links at a revision.
  assert.equal(buildCommit({ commit: "0123abcd", repo: "getdroppen/droppen", web: { digest: "sha256:00" } }), "0123abcd");
  for (const answer of [{ commit: null, repo: "getdroppen/droppen" }, { commit: "main", repo: "getdroppen/droppen" }, { commit: "0123abcd/../x", repo: "getdroppen/droppen" }, { commit: "0123ab", repo: "getdroppen/droppen" }, {}, null, "0123abcd"]) assert.equal(buildCommit(answer), null);
  // A commit the answer does not tie to this repository (a Hub's own, say) would lead nowhere: `main` instead.
  for (const repo of [undefined, "someone/fork", "getdroppen/droppen-fork"]) assert.equal(buildCommit({ commit: "0123abcd", repo }), null, String(repo));
  assert.equal(repoHref("scripts/verify-web.mjs", "0123abcd"), `${REPO}/blob/0123abcd/scripts/verify-web.mjs`);
  assert.equal(repoHref("docs/install.md#install-without-trusting-droppen-hub", "main"), `${REPO}/blob/main/docs/install.md#install-without-trusting-droppen-hub`);
  assert.equal(repoHref("crates/droppen-proto", "main"), `${REPO}/tree/main/crates/droppen-proto`);
  assert.equal(repoHref("/", "0123abcd"), REPO);

  const root = new URL("../../", import.meta.url);
  for (const lng of ["en", ...LANGS]) {
    // Inside `<main>` up to the footer, whose own "Source code" / "Docs" links are not page body paths.
    const html = draw(lng);
    const mainStart = html.indexOf("<main");
    const page = html.slice(mainStart, html.lastIndexOf("<a ", html.indexOf('data-testid="footer-docs"')));
    const links = [...page.matchAll(/<a href="(https:\/\/github\.com\/[^"]*)"[^>]*>([^<]*)<\/a>/g)].map(([, href, label]) => ({ href: href!, label: label! }));
    const paths = links.filter((l) => l.href !== REPO);
    assert.ok(paths.length >= 13, `${lng}: ${paths.length} paths`);
    for (const { href, label } of paths) {
      // A static render never asks the server: `main`; `tree/` for a directory, `blob/` for a file, that exists.
      const [, kind, path] = href.match(/^https:\/\/github\.com\/getdroppen\/droppen\/(tree|blob)\/main\/(.+)$/) ?? [];
      assert.ok(kind && path, `${lng}: ${href}`);
      const [filePath, hash] = path.split("#");
      if (!hash) assert.ok(filePath!.endsWith(label), `${lng}: "${label}" links ${path}`);
      const target = new URL(filePath!, root);
      assert.equal(kind, statSync(target).isDirectory() ? "tree" : "blob", path);
      if (hash) {
        const counts = new Map<string, number>();
        const anchors = new Set(
          [...readFileSync(target, "utf8").matchAll(/^#{1,6}\s+(.+?)\s*$/gm)].map(([, heading]) => {
            const base = heading!
              .toLowerCase()
              .replace(/[^\p{L}\p{N}\s-]/gu, "")
              .trim()
              .replace(/\s+/g, "-");
            const seen = counts.get(base) ?? 0;
            counts.set(base, seen + 1);
            return seen === 0 ? base : `${base}-${seen}`;
          }),
        );
        assert.ok(anchors.has(hash), `${lng}: #${hash} in ${filePath}`);
      }
    }
    // The repository's name, wherever the page gives it (the source in 8.3, its Security tab in 8.6).
    const repo = links.filter((l) => l.href === REPO);
    assert.equal(repo.length, 2, lng);
    assert.ok(repo.every((l) => l.label === "github.com/getdroppen/droppen"), lng);
    // No path-looking word left unlinked: only the protocol's labels, a release's asset, and the Hub's own installer URL.
    const words = text(page.replace(/<a href="https:\/\/github\.com\/[^"]*"[^>]*>[^<]*<\/a>/g, " ")).replace(/droppen\.app\/install\.sh/g, " ");
    const left = [...words.matchAll(/(?<![\w./-])(?:[\w-]+\/)+[\w.-]+|[\w-]+\.(?:md|mjs|sh|json|rs|tsx?)\b|github\.com\/\S+/g)].map((m) => m[0]);
    assert.deepEqual([...new Set(left)].filter((w) => w !== "rh/v1" && w !== "web-manifest.json"), [], lng);
  }
});

test("a vulnerability report has somewhere to go", () => {
  assert.equal(SECURITY_EMAIL, "security@droppen.app");
  const html = draw("en");
  assert.match(html, new RegExp(`<a href="mailto:${SECURITY_EMAIL}"[^>]*data-testid="security-email"`));
  assert.ok(text(html).includes("GitHub's private vulnerability reporting"));
});
