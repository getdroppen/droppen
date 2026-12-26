// New chat, session opening/copy, session list, search fold, ACP permissions, tool use, and cross-session UI audit checks.
import { AUDIT_LANGS as CLOUD_BAR_LANGS, cornerProblems, elevationTokens, inspectVisualInvariants, RULES } from "../lib/invariants.mjs";

export function createSessionChecks(ctx) {
  const { base, out, results, failures, snap } = ctx;

/**
 * The instant-chat home (`features/chat/chat-home.tsx`, docs/ui-spec.md §3):
 * the new-session layout — the question about the middle on a desktop, the
 * composer pinned to the bottom on a phone, one 48rem column — with the
 * backend switch above the composer and the warnings beside it. Six states
 * are captured: claude selected, the api backend with no provider, the
 * signed-out local login, the desktop `/chat` beside the list, claude with
 * one picture and one file attached (uploaded into the fixture through the
 * composer's own file inputs), and the refusal of a binary file the fixture's
 * chat start answers `400` for. The api tab is clicked, because no query
 * selects a backend.
 */
async function auditNewChat(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "new-chat", id, actual, expected });
  const snapshots = {};
  for (const state of ["claude", "api", "signed-out", "list", "attached", "refused"]) {
    await page.goto(`${base}ui-audit/index.html?fixture=new-chat&state=${state}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    // The form is drawn once the accounts' and composer's answers are in; the
    // list, once its chats are.
    await page.waitForSelector("textarea", { timeout: 5_000 });
    await page.waitForFunction(() => (document.body.textContent ?? "").includes("Release notes for 0.6"), undefined, { timeout: 5_000 }).catch(() => undefined);
    await page.waitForTimeout(200);
    if (state === "api") {
      await page.getByRole("tab", { name: "api" }).click();
      await page.waitForTimeout(200);
    }
    if (state === "attached") {
      // The composer's own inputs, the way a picker would fill them: one text
      // file and one picture drawn in the page (a synthetic photo, no asset).
      await page.evaluate(async () => {
        const attach = (input, file) => {
          const transfer = new DataTransfer();
          transfer.items.add(file);
          input.files = transfer.files;
          input.dispatchEvent(new Event("change", { bubbles: true }));
        };
        const inputs = [...document.querySelectorAll("[data-composer] input[type=file]")];
        const canvas = document.createElement("canvas");
        canvas.width = 96;
        canvas.height = 96;
        const ctx = canvas.getContext("2d");
        const gradient = ctx.createLinearGradient(0, 0, 96, 96);
        gradient.addColorStop(0, "#7aa7ff");
        gradient.addColorStop(1, "#1b3a67");
        ctx.fillStyle = gradient;
        ctx.fillRect(0, 0, 96, 96);
        ctx.fillStyle = "#fff";
        ctx.font = "600 14px sans-serif";
        ctx.fillText("chart", 24, 54);
        const blob = await new Promise((resolve) => canvas.toBlob(resolve, "image/png"));
        attach(inputs[0], new File(["release notes\n"], "release-notes.txt", { type: "text/plain" }));
        attach(inputs[1], new File([blob], "chart.png", { type: "image/png" }));
      });
      await page.waitForSelector('[data-attachment="image"]', { timeout: 5_000 });
      await page.waitForSelector('[data-attachment="file"]', { timeout: 5_000 });
      await page.waitForTimeout(250);
    }
    if (state === "refused") {
      // A binary file: uploaded, then refused by the chat start, and the
      // server's own sentence is the notice the state is about.
      await page.evaluate(() => {
        const input = document.querySelector("[data-composer] input[type=file]");
        const transfer = new DataTransfer();
        transfer.items.add(new File([new Uint8Array([0xff, 0xfe, 0x00])], "binary.bin", { type: "application/octet-stream" }));
        input.files = transfer.files;
        input.dispatchEvent(new Event("change", { bubbles: true }));
      });
      await page.waitForSelector('[data-attachment="file"]', { timeout: 5_000 });
      await page.locator("[data-composer] textarea").fill("take this");
      await page.waitForFunction(() => !document.querySelector('[data-variant="primary"]')?.hasAttribute("disabled"), undefined, {
        timeout: 5_000,
      });
      await page.locator('[data-variant="primary"]').click();
      await page.waitForSelector('[data-chat-new-column] [data-signal="failed"]', { timeout: 5_000 });
      await page.waitForTimeout(250);
    }
    snapshots[state] = await page.evaluate(() => {
      const rect = (e) => {
        if (!e) return null;
        const r = e.getBoundingClientRect();
        return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
      };
      const cs = (e) => (e ? getComputedStyle(e) : null);
      const composer = document.querySelector("[data-composer]");
      const region = document.querySelector("[data-chat-new-composer]");
      const column = document.querySelector("[data-chat-new-column]");
      const tabs = document.querySelector('[role="tablist"]');
      const send = document.querySelector('[data-variant="primary"]');
      const warnings = [...document.querySelectorAll('[data-signal="warn"]')].map((e) => (e.textContent ?? "").trim());
      return {
        composer: composer
          ? { rect: rect(composer), borderW: cs(composer).borderTopWidth, radius: cs(composer).borderRadius, shadow: cs(composer).boxShadow }
          : null,
        region: region ? { rect: rect(region) } : null,
        column: column ? { rect: rect(column) } : null,
        tabs: tabs ? { rect: rect(tabs), radius: cs(tabs).borderTopLeftRadius } : null,
        send: send ? { rect: rect(send), bg: cs(send).backgroundColor, radius: cs(send).borderRadius } : null,
        textarea: rect(document.querySelector("[data-composer] textarea")),
        attachments: [...document.querySelectorAll("[data-attachment]")].map((e) => e.getAttribute("data-attachment")),
        failed: [...document.querySelectorAll('[data-chat-new-column] [data-signal="failed"]')].map((e) => (e.textContent ?? "").trim()),
        hint: (document.querySelector("[data-attachment-hint]")?.textContent ?? "").trim(),
        warnings,
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
      };
    });
    // V1/V2 on the composer, the segmented tabs and the send key.
    snapshots[state].shapes = (await inspectVisualInvariants(page, { only: '[data-composer], [role="tablist"], [data-variant="primary"]' })).invalidRadiusShadow;
    await snap(page, { path: `${out}/new-chat-${state}-${theme}-${view.name}.png` });
  }
  results.push({ mode: "new-chat", theme, viewport: view.name, snapshots });

  const claude = snapshots.claude;
  if (!claude.composer) fail("new-chat.composer", null, "the composer box");
  else {
    if (claude.composer.borderW !== "1px") fail("new-chat.composer-border", claude.composer.borderW, "1px");
  }
  for (const [state, { shapes }] of Object.entries(snapshots)) {
    if (shapes.length) fail("new-chat.radius-shadow", { state, shapes: shapes.slice(0, 5) }, "V1/V2 in every state: corners on the ladder and concentric, shadows from the tokens");
  }
  if (!claude.textarea) fail("new-chat.textarea", null, "a textarea inside the composer");
  if (!claude.tabs || Math.round(claude.tabs.rect.h) !== 32) fail("new-chat.segmented-height", claude.tabs?.rect.h, "32px");
  if (!claude.send || Math.round(claude.send.rect.w) !== 30 || Math.round(claude.send.rect.h) !== 30) {
    fail("new-chat.send-size", claude.send?.rect, "30 x 30 px");
  }
  if (claude.overflow.doc > claude.overflow.win + 1) fail("new-chat.overflow", claude.overflow, "no horizontal overflow");
  if (view.name === "desktop") {
    if (!claude.column || claude.column.rect.w > 768.5) fail("new-chat.column", claude.column?.rect, "<= 48rem");
  } else {
    // The composer region is the last thing in the view: its bottom is the viewport's.
    if (!claude.region || Math.abs(claude.region.rect.y + claude.region.rect.h - view.height) > 1) {
      fail("new-chat.pinned", claude.region?.rect, "the composer at the bottom of the view");
    }
  }
  if (!snapshots.api.warnings.some((text) => /no API provider configured/.test(text))) {
    fail("new-chat.api-warning", snapshots.api.warnings, "the no-provider warning on the api backend");
  }
  if (!snapshots["signed-out"].warnings.some((text) => /signed out/.test(text))) {
    fail("new-chat.signed-out-warning", snapshots["signed-out"].warnings, "the signed-out local login warning");
  }
  // The attachments are the session composer's own chips, one of each kind,
  // and the untouched states have none.
  const attached = [...(snapshots.attached?.attachments ?? [])].sort().join(",");
  if (attached !== "file,image") fail("new-chat.attachments", snapshots.attached?.attachments, "one file and one image chip");
  if ((snapshots.claude.attachments ?? []).length !== 0) {
    fail("new-chat.no-attachments", snapshots.claude.attachments, "no chips before anything is attached");
  }
  // A claude chat says what it takes before the picker is used; the api
  // backend has no attachments at all and shows no hint.
  if (!/PNG\/JPEG\/GIF\/WebP/.test(snapshots.claude.hint ?? "")) {
    fail("new-chat.attachment-hint", snapshots.claude.hint, "the claude chat's accepted-file note");
  }
  if ((snapshots.api.hint ?? "") !== "") fail("new-chat.api-hint", snapshots.api.hint, "no attachment note on the api backend");
  // And a refused file is the server's sentence, in the failed notice style.
  if (!(snapshots.refused?.failed ?? []).some((text) => /not a UTF-8 text file/.test(text))) {
    fail("new-chat.refused", snapshots.refused?.failed, "the refusal notice for a binary file");
  }
  await page.close();
}

/** The line under the spinner for each stage of the session-opening fixture, in every language the app ships. */
const SESSION_OPENING_WORDS = {
  en: { connecting: "connecting…", loading: "loading session…", "copy-pages": "from hub · 128/256", copy: "from hub…", retrying: "cannot open · retrying" },
  "zh-CN": { connecting: "连接中…", loading: "读取会话…", "copy-pages": "从云端下载 · 128/256", copy: "从云端下载…", retrying: "打不开会话 · 重试中" },
  "zh-TW": { connecting: "連線中…", loading: "讀取工作階段…", "copy-pages": "從雲端下載 · 128/256", copy: "從雲端下載…", retrying: "無法開啟工作階段 · 重試中" },
  ja: { connecting: "接続中…", loading: "セッションを読み込み中…", "copy-pages": "ハブから取得 · 128/256", copy: "ハブから取得中…", retrying: "セッションを開けません · 再試行中" },
};

/**
 * What the session-opening fixture draws, stage by stage (`[data-audit-row]`):
 * the view, its spinner, the line under it — its words, type, and the room
 * the view's padding leaves beside it — and the bar.
 */
function sessionOpeningSnapshot(page) {
  return page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1), right: +r.right.toFixed(1) };
    };
    return {
      states: [...document.querySelectorAll("[data-audit-row]")].map((section) => {
        const opening = section.querySelector("[data-session-opening]");
        const line = section.querySelector("[data-opening-line]");
        const bar = section.querySelector("[data-opening-bar]");
        // The room the line has: the view, inside its own padding.
        const box = opening?.getBoundingClientRect();
        const pad = opening ? parseFloat(getComputedStyle(opening).paddingLeft) : 0;
        const room = box ? { left: box.left + pad, right: box.right - pad } : null;
        let words = null;
        if (line && room) {
          const r = line.getBoundingClientRect();
          const range = document.createRange();
          range.selectNodeContents(line);
          const natural = range.getBoundingClientRect().width;
          const s = getComputedStyle(line);
          words = {
            text: (line.textContent ?? "").trim(),
            rect: rect(line),
            size: s.fontSize,
            font: s.fontFamily,
            // Cut short (an ellipsis or a clip) or out of the view's padded box.
            cut: line.scrollWidth > line.clientWidth || natural > r.width + 0.5,
            inside: r.left >= room.left - 0.5 && r.right <= room.right + 0.5,
            free: +(room.right - room.left - r.width).toFixed(1),
          };
        }
        return {
          name: section.dataset.auditRow,
          stage: opening?.getAttribute("data-session-opening") ?? null,
          view: rect(section.querySelector("[data-session-view]")),
          spinner: rect(opening?.querySelector("svg")),
          words,
          bar: bar ? { rect: rect(bar), radius: getComputedStyle(bar).borderRadius, fill: rect(bar.firstElementChild) } : null,
        };
      }),
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
}

/**
 * A session opening with nothing to show yet (`?fixture=session-opening`), in
 * each stage of its wait, in every language the app ships: the spinner where
 * it always was, in the middle of the view; under it, one line in mono at
 * 11px saying the stage's words, whole (no ellipsis, no clip) inside the
 * view's padding at a phone's width as on a desktop; and the thin bar, 2px
 * tall and square, only where there is a total (the copy's pages), filled to
 * its share. Captured: the whole fixture in each language, and in English
 * and Chinese each stage's view on its own (the spinner held still). Each
 * stage's free space beside its line is in measurements.json.
 */
async function auditSessionOpening(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "session-opening", id, actual, expected });
  for (const lang of CLOUD_BAR_LANGS) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=session-opening&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-fixture-root]");
    // The line is said only once the wait has gone on for a moment (`OPENING_DELAY_MS`).
    await page.waitForFunction(() => document.querySelectorAll("[data-opening-line]").length === document.querySelectorAll("[data-audit-row]").length);
    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    if (tall > view.height) await page.setViewportSize({ width: view.width, height: tall });
    await page.waitForTimeout(250);
    const before = await sessionOpeningSnapshot(page);
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/session-opening${tag}-${theme}-${view.name}.png`, animations: "disabled" });
    if (lang === "en" || lang === "zh-CN") {
      for (const state of before.states) {
        await snap(page.locator(`[data-audit-row="${state.name}"] [data-session-view]`), { path: `${out}/session-opening-${state.name}${tag}-${theme}-${view.name}.png`, animations: "disabled" });
      }
    }
    results.push({ mode: "session-opening", lang, theme, viewport: view.name, before });
    for (const state of before.states) {
      const where = { lang, state: state.name };
      const stage = state.name.startsWith("copy") ? "copy" : state.name;
      if (state.stage !== stage) fail("session-opening.stage", { ...where, stage: state.stage }, stage);
      // The spinner in the middle of the view, the line or none: it does not move when the words come.
      const centred = state.spinner && state.view
        && Math.abs(state.spinner.x + state.spinner.w / 2 - (state.view.x + state.view.w / 2)) <= 1
        && Math.abs(state.spinner.y + state.spinner.h / 2 - (state.view.y + state.view.h / 2)) <= 1;
      if (!centred) fail("session-opening.spinner", { ...where, spinner: state.spinner, view: state.view }, "the spinner in the middle of the view");
      const w = state.words;
      if (!w) {
        fail("session-opening.line", where, "a line under the spinner");
        continue;
      }
      if (w.text !== SESSION_OPENING_WORDS[lang][state.name]) fail("session-opening.words", { ...where, text: w.text }, SESSION_OPENING_WORDS[lang][state.name]);
      if (w.size !== "11px" || !/mono/i.test(w.font)) fail("session-opening.type", { ...where, size: w.size, font: w.font }, "mono 11px (text-2xs)");
      if (w.cut || !w.inside) fail("session-opening.truncated", { ...where, text: w.text, words: w.rect, free: w.free }, "the line whole, inside the view's padding");
      const bottom = Math.max(w.rect.y + w.rect.h, state.bar ? state.bar.rect.y + state.bar.rect.h : 0);
      if (state.view && bottom > state.view.y + state.view.h + 0.5) fail("session-opening.below", { ...where, bottom, view: state.view }, "the line and the bar inside the view");
      if (state.name === "copy-pages") {
        const b = state.bar;
        if (!b || Math.round(b.rect.h) !== 2 || parseFloat(b.radius) > 0) fail("session-opening.bar", { ...where, bar: b }, "a 2px square bar");
        else if (Math.abs(b.fill.w - b.rect.w / 2) > 0.5) fail("session-opening.bar-fill", { ...where, bar: b }, "filled to 128 of 256");
      } else if (state.bar) {
        fail("session-opening.no-bar", { ...where, bar: state.bar }, "no bar without a total");
      }
    }
    if (before.overflow.doc > before.overflow.win + 1) fail("session-opening.overflow", { lang, ...before.overflow }, "no horizontal overflow");
  }
  await page.close();
}

/** The reason a session with no copy here gives, by state, in every language the app ships (`offlineMessages`). */
const NO_COPY_WORDS = {
  en: { offline: "the device is offline, and there is no copy of this session here yet", "no-copy": "there is no copy of this session on this device yet" },
  "zh-CN": { offline: "设备离线，这台设备上还没有这个会话的副本", "no-copy": "这台设备上还没有这个会话的副本" },
  "zh-TW": { offline: "裝置離線，本裝置上還沒有這個工作階段的副本", "no-copy": "這台裝置上還沒有這個工作階段的副本" },
  ja: { offline: "デバイスはオフラインで、ここにはまだこのセッションのコピーがありません", "no-copy": "このデバイスにはまだこのセッションのコピーがありません" },
};

/**
 * The foot of a session with no copy on this device yet
 * (`?fixture=no-copy`): the session composer's box, read-only, the reason
 * its placeholder — the device offline (the hub says so), or only the copy
 * missing (online, or not said yet) — in every language the app ships.
 * Checked: the words themselves, the box disabled, its 1px square frame, and
 * the reason whole in the box at either width — on as many lines as it takes
 * (a phone sets form text at 16px), none of them cut off: the words laid out
 * in the textarea's font and width are no taller than the room inside its
 * padding. Captured: `no-copy[-<lang>]-<theme>-<viewport>.png`, the fixture
 * alone.
 */
async function auditNoCopy(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "no-copy", id, actual, expected });
  for (const [lang, words] of Object.entries(NO_COPY_WORDS)) {
    await page.goto(`${base}ui-audit/index.html?fixture=no-copy&lang=${lang}&theme=${theme}`);
    await page.waitForSelector("[data-fixture-root] textarea");
    await page.evaluate(() => document.fonts.ready);
    await page.waitForTimeout(250);
    const tokens = await elevationTokens(page);
    const before = await page.evaluate(() => ({
      rows: [...document.querySelectorAll("[data-audit-row]")].map((row) => {
        const area = row.querySelector("textarea");
        const box = row.querySelector("[data-composer]");
        const cs = area ? getComputedStyle(area) : null;
        const bs = box ? getComputedStyle(box) : null;
        // The placeholder can be neither selected nor measured: the same words, laid out as the textarea lays them out.
        let text = null;
        if (area && cs) {
          const probe = document.createElement("div");
          const width = area.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
          Object.assign(probe.style, { position: "absolute", visibility: "hidden", width: `${width}px`, font: cs.font, lineHeight: cs.lineHeight, letterSpacing: cs.letterSpacing, whiteSpace: "pre-wrap", overflowWrap: "break-word" });
          probe.textContent = area.placeholder;
          document.body.append(probe);
          const height = probe.getBoundingClientRect().height;
          probe.remove();
          const lineHeight = parseFloat(cs.lineHeight);
          text = { lines: Math.round(height / lineHeight), height: +height.toFixed(1), room: +(area.clientHeight - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom)).toFixed(1), fontSize: cs.fontSize, width: +width.toFixed(1) };
        }
        return {
          name: row.getAttribute("data-audit-row"),
          placeholder: area?.placeholder ?? null,
          disabled: area?.disabled ?? null,
          text,
          box: bs ? { borderW: bs.borderTopWidth, radius: bs.borderRadius, shadow: bs.boxShadow } : null,
        };
      }),
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    }));
    await snap(page.locator("[data-fixture-root]"), { path: `${out}/no-copy${lang === "en" ? "" : `-${lang}`}-${theme}-${view.name}.png` });
    results.push({ mode: "no-copy", lang, theme, viewport: view.name, before });
    for (const [name, text] of Object.entries(words)) {
      const row = before.rows.find((r) => r.name === name);
      const where = { lang, state: name };
      if (row?.placeholder !== text) fail("no-copy.words", { ...where, text: row?.placeholder ?? null }, text);
      if (row?.disabled !== true) fail("no-copy.read-only", where, "a disabled composer");
      const corners = await cornerProblems(page, `[data-audit-row=${JSON.stringify(name)}] [data-composer]`);
      if (!row?.box || row.box.borderW !== "1px" || corners.length || RULES.shadowProblem(row.box.shadow, tokens)) {
        fail("no-copy.box", { ...where, box: row?.box ?? null, corners }, "a 1px frame, its corners on the ladder, no shadow but a token's");
      }
      if (!row?.text || row.text.height > row.text.room + 0.5) fail("no-copy.whole", { ...where, text: row?.text ?? null }, "the reason whole in the box, no line cut off");
    }
    if (before.overflow.doc > before.overflow.win + 1) fail("no-copy.overflow", { lang, ...before.overflow }, "no horizontal overflow");
  }
  await page.close();
}

/** The banner over a session drawn from the device's copy, in the two languages its screenshots are taken in. */
const COPY_BANNER_WORDS = {
  en: "showing the copy saved on this device — updating…",
  "zh-CN": "正在显示这台设备上保存的副本 — 更新中…",
};
/** What the composer says while it waits for the machine's state, which it needs before it sends anything (#571's words). */
const COPY_COMPOSER_WORDS = { en: "loading session…", "zh-CN": "读取会话…" };
/** What the read-only composer says while the page is on the copy, the machine away: the copy's own reason. */
const COPY_OFFLINE_WORDS = { en: "the device is offline — this is a read-only copy", "zh-CN": "设备离线 — 这是只读副本" };
/** The session the fixture draws from its copy: its first and last items' words. */
const COPY_FIRST_WORDS = "The relay drops idle sockets after a minute.";
const COPY_LAST_WORDS = "three beats go unanswered";
/**
 * What the composer's pickers and gauges would say over the copy without the
 * machine's state: the list's first model, its default effort, the CLI's
 * default permission, the local login's quota. None of it is the session's.
 * The same in every language: an effort and a permission are the CLI's own
 * values, never translated.
 */
const COPY_DEFAULT_WORDS = ["fable", "medium", "acceptEdits", "88%", "64%"];
/** What they say under the machine's own state: the session's model, effort and permission, its account's quota, its context. */
const COPY_OWN_WORDS = ["sonnet", "low", "plan", "37%", "21%", "42%"];
/** Han or kana: nothing in the composer's row is in the page's language, so none of it may be in Chinese or Japanese. */
const CJK = /[\u3040-\u30ff\u3400-\u9fff\uf900-\ufaff]/;
/** The account the session runs on, which only the machine's state names, and what the header's badge says of a session bound to none. */
const COPY_ACCOUNT_WORDS = "work";
const COPY_UNBOUND_WORDS = { en: "no account", "zh-CN": "无账号" };
/** The name other agents message the session by, which only the machine's state says, and the chip's tooltip. */
const COPY_AGENT_NAME = "droppen-e1";
const COPY_AGENT_HINT = {
  en: "other agent sessions can message this session by this name",
  "zh-CN": "其他 agent 会话可以用这个名称给这个会话发消息",
};

/**
 * droppen.app on the machine itself, opening a session from the device's copy
 * (`?fixture=session-from-copy`): the real session view drawn at once, the
 * transcript from its first item to its last, under the banner that says it
 * is the copy saved on this device — its existing words, mono at 11px, whole
 * (no ellipsis, no clip) at a phone's width as on a desktop — and no loading
 * line anywhere. Under it the composer waits for the machine's state: the
 * text editable, the send button disabled, and the box saying it is loading
 * the session, not that the session is busy. Nothing the machine's state
 * alone can say is shown in the meantime: no model, effort or permission
 * picker, no quota and no context in the composer's row, and no account in
 * the header — nor the agent name the copy's row still holds. Then the same
 * session once the machine has answered (`&state=live`): the banner gone,
 * and those showing the session's own values, the agent name its running CLI
 * goes by on a 20px mono chip in the header's metadata row, whole, with the
 * tooltip that says what it is for. How far the composer and the header's
 * metadata moved between the two is in measurements.json (`shift`). And the same session with the
 * machine away and the page on its copy (`&state=offline`): the transcript
 * the copy serves, the composer read-only with the copy's reason, and again
 * nothing only the machine's state can say — no model, effort or permission
 * (which would be the static fallback list's), no quota (the local login's)
 * and no context in the row, nothing there to press or open, and no account
 * in the header. Captured in English and Chinese.
 */
async function auditSessionFromCopy(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "session-from-copy", id, actual, expected });
  for (const lang of Object.keys(COPY_BANNER_WORDS)) {
    const drawn = {};
    for (const variant of ["copy", "live", "offline"]) {
      await page.goto(`${base}ui-audit/index.html?fixture=session-from-copy&lang=${lang}&theme=${theme}${variant === "copy" ? "" : `&state=${variant}`}`);
      await page.evaluate(() => document.fonts.ready);
      if (variant === "live") {
        await page.waitForFunction(
          (waiting) => {
            const box = document.querySelector("[data-session-view] textarea");
            return !!box && box.getAttribute("placeholder") !== waiting && !document.querySelector('[data-session-view] [data-signal="reconnecting"]');
          },
          COPY_COMPOSER_WORDS[lang],
        );
      } else if (variant === "offline") {
        await page.waitForFunction((reason) => document.querySelector("[data-session-view] textarea")?.getAttribute("placeholder") === reason, COPY_OFFLINE_WORDS[lang]);
      } else {
        await page.waitForSelector('[data-session-view] [data-signal="reconnecting"]');
      }
      await page.waitForFunction((words) => document.body.innerText.includes(words), COPY_LAST_WORDS);
      await page.waitForTimeout(250);
      drawn[variant] = await auditSessionFromCopyState(page, theme, view, lang, variant, fail);
    }
    const { copy, live } = drawn;
    // Where the state coming in moved things: the composer's top edge (the
    // transcript's bottom), its row of chips, and the header's metadata row
    // and the first thing after the account in it (the git branch).
    const shift = (a, b, key) => (a && b ? +(b[key] - a[key]).toFixed(1) : null);
    results.push({
      mode: "session-from-copy-shift",
      lang,
      theme,
      viewport: view.name,
      shift: {
        composerTop: shift(copy.composerBox, live.composerBox, "y"),
        chipsRowHeight: shift(copy.chips?.rect, live.chips?.rect, "h"),
        metadataRowHeight: shift(copy.metadata?.rect, live.metadata?.rect, "h"),
        branchX: shift(copy.metadata?.branch, live.metadata?.branch, "x"),
      },
    });
  }
  await page.close();
}

/**
 * One state of the session-from-copy fixture, measured, captured and checked:
 * drawn from the copy while the machine is asked (`copy`), once it has
 * answered (`live`), or on the copy while the machine is away (`offline`).
 * Returns the boxes the shift between the first two is read from.
 */
async function auditSessionFromCopyState(page, theme, view, lang, variant, fail) {
  const live = variant === "live";
  if (live && view.name === "mobile") {
    const collapsedTa = page.locator("[data-session-view] [data-composer-collapsed] textarea");
    if ((await collapsedTa.count()) > 0) {
      await collapsedTa.click();
      await page.waitForTimeout(80);
    }
  }
  const state = await page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const banner = document.querySelector('[data-session-view] [data-signal="reconnecting"]');
    let words = null;
    if (banner) {
      const s = getComputedStyle(banner);
      const range = document.createRange();
      range.selectNodeContents(banner);
      const natural = range.getBoundingClientRect();
      const box = banner.getBoundingClientRect();
      words = {
        text: (banner.textContent ?? "").trim(),
        rect: rect(banner),
        size: s.fontSize,
        font: s.fontFamily,
        cut: banner.scrollWidth > banner.clientWidth || natural.right > box.right - parseFloat(s.paddingRight) + 0.5,
        lines: Math.round(natural.height / parseFloat(s.lineHeight)),
      };
    }
    const box = document.querySelector("[data-session-view] textarea");
    const send = document.querySelector('[data-session-view] button[data-variant="primary"]');
    const isVisible = (e) => {
      if (!e) return false;
      const r = e.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return false;
      const s = getComputedStyle(e);
      return s.display !== "none" && s.visibility !== "hidden";
    };
    const composerBox = document.querySelector("[data-session-view] [data-composer]");
    // Only visible controls count: bottom toolbar row + visible tray slot (wide extra or narrow summary chip).
    const chips = document.querySelector("[data-session-view] [data-composer-bar]") ?? composerBox?.lastElementChild ?? null;
    const trayExtraEl = document.querySelector("[data-session-view] [data-tray-extra]");
    const traySummaryEl = document.querySelector("[data-session-view] [data-tray-summary]");
    const trayExtraVisible = isVisible(trayExtraEl);
    const traySummaryVisible = isVisible(traySummaryEl);
    const visibleRoots = [chips, trayExtraVisible ? trayExtraEl : null].filter(Boolean);
    // The header's second row: the session's source, account, branch, model drift and size.
    const metadata = document.querySelector("[data-session-view] header")?.children[1] ?? null;
    // The chip that copies the name other agents message the session by.
    const chip = document.querySelector("[data-session-view] header [data-agent-name]");
    let agentName = null;
    if (chip) {
      const s = getComputedStyle(chip);
      const name = chip.querySelector("span");
      agentName = {
        text: (chip.textContent ?? "").trim(),
        title: chip.getAttribute("title"),
        rect: rect(chip),
        size: s.fontSize,
        font: s.fontFamily,
        radius: s.borderRadius,
        inRow: !!metadata?.contains(chip),
        cut: !name || name.scrollWidth > name.clientWidth,
      };
    }
    const barText = chips ? chips.innerText.replace(/\s+/g, " ").trim() : "";
    const comboboxes = chips ? [...chips.querySelectorAll('[role="combobox"]')].filter(isVisible) : [];
    const modelTrigger = comboboxes[0] ?? null;
    const effortTrigger = comboboxes.find((el) => el.querySelector("[data-effort-value]")) ?? null;
    const effortShortEl = effortTrigger?.querySelector("[data-effort-short]") ?? null;
    const visibleModelText = modelTrigger ? modelTrigger.innerText.replace(/\s+/g, " ").trim() : "";
    const visibleEffortText = effortTrigger ? effortTrigger.innerText.replace(/\s+/g, " ").trim() : "";
    const effortShortAriaHidden = effortShortEl?.getAttribute("aria-hidden") === "true";
    const effortBeforeContent = effortShortEl ? getComputedStyle(effortShortEl, "::before").content : "none";
    const effortShortStyle = effortShortEl ? getComputedStyle(effortShortEl) : null;
    const visibleEffortShort =
      effortShortEl &&
      effortShortStyle &&
      effortShortStyle.display !== "none" &&
      effortShortStyle.visibility !== "hidden" &&
      effortBeforeContent &&
      effortBeforeContent !== "none" &&
      effortBeforeContent !== '""'
        ? effortBeforeContent.replace(/^["']|["']$/g, "")
        : "";
    const effortDescIds = (effortTrigger?.getAttribute("aria-describedby") ?? "").trim().split(/\s+/).filter(Boolean);
    const effortAccessibleDesc = effortDescIds
      .map((id) => document.getElementById(id))
      .filter((el) => {
        if (!el || el.getAttribute("aria-hidden") === "true") return false;
        const s = getComputedStyle(el);
        return s.display !== "none" && s.visibility !== "hidden";
      })
      .map((el) => (el.textContent ?? "").replace(/\s+/g, " ").trim())
      .filter(Boolean)
      .join(" ");
    const visibleOpeners = (root) =>
      [...root.querySelectorAll('[role="combobox"], [aria-haspopup], [aria-expanded]')].filter(isVisible).length;
    const visibleEnabled = (root) =>
      [...root.querySelectorAll("button")].filter((b) => isVisible(b) && !b.disabled).length;
    const visibleMarks = (root) =>
      [...root.querySelectorAll("[data-signal]")].filter(isVisible).length;
    return {
      agentName,
      banner: words,
      composer: box ? { placeholder: box.getAttribute("placeholder"), editable: !box.disabled, send: send ? !send.disabled : null } : null,
      composerBox: rect(composerBox),
      trayExtraVisible,
      traySummaryVisible,
      traySummaryText: traySummaryVisible ? traySummaryEl.innerText.replace(/\s+/g, " ").trim() : "",
      chips: chips
        ? {
            rect: rect(chips),
            barText,
            visibleModelText,
            visibleEffortText,
            visibleEffortShort,
            effortShortAriaHidden,
            effortAccessibleDesc,
            text: visibleRoots.map((r) => r.innerText.replace(/\s+/g, " ").trim()).filter(Boolean).join(" "),
            // Every visible control that opens something: model, effort, permission, and visible quota/summary trigger.
            openers: visibleRoots.reduce((n, r) => n + visibleOpeners(r), 0) + (traySummaryVisible ? 1 : 0),
            enabled: visibleRoots.reduce((n, r) => n + visibleEnabled(r), 0),
            marks: visibleRoots.reduce((n, r) => n + visibleMarks(r), 0),
            // What the row holds, and where: a value arriving moves what comes after it.
            items: [...chips.children].map((e) => ({ text: e.innerText.trim(), ...rect(e) })).filter((e) => e.w > 1),
          }
        : null,
      metadata: metadata
        ? { rect: rect(metadata), text: metadata.innerText.replace(/\s+/g, " ").trim(), branch: rect(metadata.querySelector('[title="main"]')) }
        : null,
      opening: document.querySelectorAll("[data-session-opening]").length,
      text: document.body.innerText,
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
  // On narrow viewports (`!trayExtraVisible`), open the visible summary chip in both `live` and `offline` states to inspect its popover contents.
  let summaryPopoverText = "";
  let summaryPopoverSections = [];
  if ((live || variant === "offline") && !state.trayExtraVisible && state.traySummaryVisible) {
    await page.locator("[data-session-view] [data-tray-summary]").click();
    await page.waitForSelector("[data-tray-summary-popover]", { timeout: 3000 }).catch(() => undefined);
    await page.waitForTimeout(150);
    const pop = await page.evaluate(() => {
      const el = document.querySelector("[data-tray-summary-popover]");
      if (!el) return { text: "", sections: [] };
      const sections = [...el.querySelectorAll("[data-summary-section]")].map((s) => s.getAttribute("data-summary-section") ?? "");
      return { text: el.innerText.replace(/\s+/g, " ").trim(), sections };
    });
    summaryPopoverText = pop.text;
    summaryPopoverSections = pop.sections;
    await page.keyboard.press("Escape");
    await page.waitForTimeout(150);
  }
  if (state.agentName) state.agentName.corners = await cornerProblems(page, "[data-session-view] header [data-agent-name]");
  const tag = `${variant === "copy" ? "" : `-${variant}`}${lang === "en" ? "" : `-${lang}`}`;
  await snap(page, { path: `${out}/session-from-copy${tag}-${theme}-${view.name}.png`, animations: "disabled" });
  const { text, ...measured } = state;
  results.push({ mode: `session-from-copy${variant === "copy" ? "" : `-${variant}`}`, lang, theme, viewport: view.name, ...measured, summaryPopoverText, summaryPopoverSections });
  const where = { lang, state: variant };
  if (!text.includes(COPY_FIRST_WORDS) || !text.includes(COPY_LAST_WORDS)) fail("session-from-copy.transcript", where, "the copy's transcript drawn, first item to last");
  if (state.opening > 0) fail("session-from-copy.opening", { ...where, opening: state.opening }, "no loading line over a drawn transcript");
  if (state.overflow.doc > state.overflow.win + 1) fail("session-from-copy.overflow", { ...where, ...state.overflow }, "no horizontal overflow");
  const c = state.composer;
  const chipWords = state.chips?.text ?? "";
  const barWords = state.chips?.barText ?? "";
  const header = state.metadata?.text ?? "";
  // The agent name: the live machine's, on a mono 11px chip (20px desktop,
  // 36px touch) in the metadata row, whole, its corner on the ladder, with its tooltip; never the copy's.
  const name = state.agentName;
  const wantAgentH = view.name === "mobile" ? 36 : 20;
  if (live) {
    if (
      !name ||
      name.text !== COPY_AGENT_NAME ||
      name.title !== COPY_AGENT_HINT[lang] ||
      !name.inRow ||
      name.size !== "11px" ||
      !/mono/i.test(name.font) ||
      Math.abs(name.rect.h - wantAgentH) > 0.5 ||
      name.corners.length ||
      name.cut
    ) {
      fail("session-from-copy.live-agent-name", { ...where, agentName: name }, `"${COPY_AGENT_NAME}" whole on a ${wantAgentH}px chip in the metadata row, its corner on the ladder, mono 11px, titled "${COPY_AGENT_HINT[lang]}"`);
    }
  } else if (name) {
    fail("session-from-copy.agent-name", { ...where, agentName: name }, "no agent name while the header shows the copy: its CLI may be long gone");
  }
  if (variant === "offline") {
    if (!c || c.placeholder !== COPY_OFFLINE_WORDS[lang] || c.editable || c.send !== false) {
      fail("session-from-copy.offline-composer", { ...where, composer: c }, `a read-only box saying "${COPY_OFFLINE_WORDS[lang]}", its send button disabled`);
    }
    // The row as it is while the machine's state is not in, with attach (and
    // the camera, on a phone) and send disabled as the read-only box has them.
    // Existing sessions omit connection state from the tray, so an offline copy
    // has no quota/context/checklist and renders no tray summary chip at all.
    const visibleOfflineText = [chipWords, state.traySummaryText, summaryPopoverText].filter(Boolean).join(" ");
    const shownWords = [...COPY_DEFAULT_WORDS, ...COPY_OWN_WORDS].filter((w) => visibleOfflineText.includes(w));
    const barOpeners = state.chips ? state.chips.openers - (state.traySummaryVisible ? 1 : 0) : 0;
    if (
      !state.chips ||
      chipWords !== "" ||
      barOpeners > 0 ||
      state.chips.enabled > 0 ||
      state.chips.marks > 0 ||
      shownWords.length > 0 ||
      state.traySummaryVisible
    ) {
      fail(
        "session-from-copy.offline-chips",
        {
          ...where,
          chips: state.chips,
          traySummaryVisible: state.traySummaryVisible,
          traySummaryText: state.traySummaryText,
          summaryPopoverText,
          summaryPopoverSections,
          shown: shownWords,
        },
        "no model, effort, permission, quota, context or summary chip on an offline copy, no mark, and nothing there to press or open",
      );
    }
    if (header.includes(COPY_ACCOUNT_WORDS) || header.includes(COPY_UNBOUND_WORDS[lang])) {
      fail("session-from-copy.offline-account", { ...where, header }, "no account in the header while the page is on the copy");
    }
    return state;
  }
  if (live) {
    if (state.banner) fail("session-from-copy.live-banner", { ...where, banner: state.banner.text }, "no banner once the machine has answered");
    if (!c || c.placeholder === COPY_COMPOSER_WORDS[lang] || !c.editable) {
      fail("session-from-copy.live-composer", { ...where, composer: c }, "an editable box that no longer waits for the session");
    }
    if (!state.trayExtraVisible && (!state.traySummaryVisible || !summaryPopoverText)) {
      fail("session-from-copy.live-summary", { ...where, traySummaryVisible: state.traySummaryVisible, summaryPopoverText }, "visible narrow tray summary chip opening its details popover on mobile");
    }
    const visModel = state.chips?.visibleModelText ?? "";
    const visEffort = state.chips?.visibleEffortText ?? "";
    const visEffortShort = state.chips?.visibleEffortShort ?? "";
    const effortShortAriaHidden = state.chips?.effortShortAriaHidden === true;
    const effortAccessibleDesc = state.chips?.effortAccessibleDesc ?? "";
    if (state.trayExtraVisible) {
      const missing = COPY_OWN_WORDS.filter((w) => !chipWords.includes(w));
      const defaults = COPY_DEFAULT_WORDS.filter((w) => chipWords.includes(w));
      if (
        !visModel.includes("sonnet") ||
        !visEffort.includes("low") ||
        !effortAccessibleDesc.includes("low") ||
        missing.length ||
        defaults.length ||
        CJK.test(barWords) ||
        (state.chips?.openers ?? 0) < 4
      ) {
        fail("session-from-copy.live-chips", { ...where, chips: state.chips, missing, defaults }, `the session's own visible ${COPY_OWN_WORDS.join(", ")}, untranslated, accessible effort description, and its model, effort and permission pickers`);
      }
    } else {
      // Narrow layout: verify visible model text, visible aria-hidden short effort ("L"), explicit aria-describedby full rung ("low", independent of title or hidden textContent), visible permission, and opened summary popover quota/context separately.
      const narrowSurface = [barWords, effortAccessibleDesc, summaryPopoverText].filter(Boolean).join(" ");
      const defaults = COPY_DEFAULT_WORDS.filter((w) => narrowSurface.includes(w));
      const missingPopover = ["37%", "21%", "42%"].filter((w) => !summaryPopoverText.includes(w));
      if (
        !visModel.includes("sonnet") ||
        visEffortShort !== "L" ||
        !effortShortAriaHidden ||
        !effortAccessibleDesc.includes("low") ||
        !barWords.includes("plan") ||
        missingPopover.length ||
        defaults.length ||
        CJK.test(barWords) ||
        (state.chips?.openers ?? 0) < 4
      ) {
        fail(
          "session-from-copy.live-chips",
          { ...where, chips: state.chips, summaryPopoverText, missingPopover, defaults },
          `visible model "sonnet", visible aria-hidden short effort "L", aria-describedby full effort "low", visible permission "plan", 4 visible openers, and summary popover readouts 37%/21%/42%`,
        );
      }
    }
    if (!header.includes(COPY_ACCOUNT_WORDS)) fail("session-from-copy.live-account", { ...where, header }, `the account the session runs on, "${COPY_ACCOUNT_WORDS}"`);
    return state;
  }
  if (!state.banner) {
    fail("session-from-copy.banner", where, "the banner over a transcript drawn from the copy");
  } else {
    if (state.banner.text !== COPY_BANNER_WORDS[lang]) fail("session-from-copy.words", { ...where, text: state.banner.text }, COPY_BANNER_WORDS[lang]);
    if (state.banner.size !== "11px" || !/mono/i.test(state.banner.font)) fail("session-from-copy.type", { ...where, size: state.banner.size, font: state.banner.font }, "mono 11px (text-2xs)");
    if (state.banner.cut) fail("session-from-copy.truncated", { ...where, banner: state.banner }, "the banner's words whole");
  }
  if (!c || c.placeholder !== COPY_COMPOSER_WORDS[lang] || !c.editable || c.send !== false) {
    fail("session-from-copy.composer", { ...where, composer: c }, `an editable box saying "${COPY_COMPOSER_WORDS[lang]}", its send button disabled`);
  }
  // Neither the defaults nor anything else: the row holds attach and send alone.
  const shown = [...COPY_DEFAULT_WORDS, ...COPY_OWN_WORDS].filter((w) => chipWords.includes(w));
  if (!state.chips || chipWords !== "" || state.chips.openers > 0) {
    fail("session-from-copy.chips", { ...where, chips: state.chips, shown }, "no model, effort, permission, quota or context in the composer's row, and nothing there to pick");
  }
  if (header.includes(COPY_ACCOUNT_WORDS) || header.includes(COPY_UNBOUND_WORDS[lang])) {
    fail("session-from-copy.account", { ...where, header }, "no account in the header before the machine has named it");
  }
  return state;
}

/**
 * The session sidebar grouped by directory (`?fixture=session-list`): the
 * headings keep the order work was started in while the quiet-but-newer
 * projects sit above the loud-older one, and only rows move inside a group.
 * Its rows are small rounded cards (docs/ui-spec.md §3): V1/V2 hold on every
 * row, heading, badge and state edge, at rest (the open session's row drawn)
 * and with a working row under the pointer, whose fill brings its edge into
 * the corner check.
 */
async function auditSessionList(theme, view, context) {
  const page = await context.newPage();
  await page.goto(`${base}ui-audit/index.html?fixture=session-list&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-audit-row='sidebar'] [data-label]");
  const headings = await page.evaluate(() =>
    [...document.querySelectorAll("[data-audit-row='sidebar'] [data-label]")].map((e) => e.textContent),
  );
  await snap(page.locator("[data-fixture-root]"), { path: `${out}/session-list-${theme}-${view.name}.png`, animations: "disabled" });
  const current = await page.locator('[data-audit-row="sidebar"] a[aria-current="page"]').count();
  const resting = (await inspectVisualInvariants(page)).invalidRadiusShadow;
  await page.locator('[data-audit-row="sidebar"] a[href$="/gamma-4"]').hover();
  const hovered = (await inspectVisualInvariants(page)).invalidRadiusShadow;
  await snap(page.locator("[data-fixture-root]"), { path: `${out}/session-list-hover-${theme}-${view.name}.png`, animations: "disabled" });
  results.push({ mode: "session-list", theme, viewport: view.name, headings, current, resting, hovered });
  // beta started newest, then gamma; alpha is loudest but oldest.
  const expected = ["beta", "gamma", "alpha"];
  if (headings.join(",") !== expected.join(","))
    failures.push({ theme, viewport: view.name, fixture: "session-list", id: "session-list.headings", actual: headings, expected });
  if (current !== 1)
    failures.push({ theme, viewport: view.name, fixture: "session-list", id: "session-list.current", actual: current, expected: "the open session's row, once" });
  if (resting.length || hovered.length)
    failures.push({
      theme,
      viewport: view.name,
      fixture: "session-list",
      id: "session-list.radius-shadow",
      actual: { resting: resting.slice(0, 5), hovered: hovered.slice(0, 5) },
      expected: "V1/V2 on the rows, headings, badges and edges, at rest and with a working row hovered",
    });
  await page.close();
}

/**
 * Real-browser verification of in-session search over lazy-mounted `<details>`
 * folds (1-level `ToolLine`, 2-level `StepGroup -> ToolLine`, and manual fold
 * expansion on an idle session). Runs both normal scheduling and a deterministic
 * rAF-before-commit race (rAF firing before React's MessageChannel commit) so
 * any regression back to rAF-based settling fails this audit gate.
 */
async function auditSearchLazyFold(theme, view, context) {
  const inspectHit = async (page, needle, rowTi) =>
    page.evaluate(
      ({ needle, rowTi }) => {
        const scroller = document.querySelector("[data-audit-scroller]");
        const row = document.querySelector(`[data-ti="${rowTi}"]`);
        const sg = document.querySelector("details[data-step-group]");
        const innerDetails = row?.querySelector("details");
        const scrollerRect = scroller.getBoundingClientRect();
        let hitRect = null;
        let foundText = false;
        if (row) {
          const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
          for (let n = walker.nextNode(); n; n = walker.nextNode()) {
            const idx = n.data.indexOf(needle);
            if (idx >= 0) {
              foundText = true;
              const range = document.createRange();
              range.setStart(n, idx);
              range.setEnd(n, idx + needle.length);
              const r = range.getBoundingClientRect();
              hitRect = { top: +r.top.toFixed(1), bottom: +r.bottom.toFixed(1), height: +r.height.toFixed(1) };
              break;
            }
          }
        }
        const activeSet = CSS.highlights?.get("rh-search-active");
        const activeTexts = activeSet ? [...activeSet].map((r) => r.toString()) : [];
        const inViewport =
          hitRect !== null &&
          hitRect.height > 0 &&
          hitRect.top >= scrollerRect.top - 2 &&
          hitRect.bottom <= scrollerRect.bottom + 2;
        const scrollerCenter = (scrollerRect.top + scrollerRect.bottom) / 2;
        const hitCenter = hitRect ? (hitRect.top + hitRect.bottom) / 2 : null;
        const centerOffsetPx = hitCenter !== null ? +Math.abs(hitCenter - scrollerCenter).toFixed(1) : null;
        return {
          stepGroupOpen: sg ? sg.open : null,
          innerDetailsOpen: innerDetails ? innerDetails.open : null,
          foundText,
          inViewport,
          centerOffsetPx,
          activeHighlighted: activeTexts.some((t) => t.includes(needle)),
        };
      },
      { needle, rowTi },
    );

  const runMode = async (mode, raceRaf) => {
    const page = await context.newPage();
    if (raceRaf) {
      await page.addInitScript(() => {
        const origRaf = window.requestAnimationFrame.bind(window);
        const origCancel = window.cancelAnimationFrame.bind(window);
        const cancelled = new Set();
        const nativeIds = new Map();
        let nextId = 1;
        let burst = 0;
        let resetScheduled = false;
        window.requestAnimationFrame = (cb) => {
          const id = nextId++;
          if (burst >= 8) {
            // Yield to real rAF if a loop schedules >8 frames in one macrotask
            // so recursive rAF callers cannot starve the event loop.
            const nativeId = origRaf((t) => {
              nativeIds.delete(id);
              if (!cancelled.delete(id)) cb(t);
            });
            nativeIds.set(id, nativeId);
            return id;
          }
          burst++;
          if (!resetScheduled) {
            resetScheduled = true;
            setTimeout(() => {
              burst = 0;
              resetScheduled = false;
            }, 0);
          }
          queueMicrotask(() => {
            if (cancelled.delete(id)) return;
            cb(performance.now());
          });
          return id;
        };
        window.cancelAnimationFrame = (id) => {
          cancelled.add(id);
          const nativeId = nativeIds.get(id);
          if (nativeId !== undefined) {
            nativeIds.delete(id);
            origCancel(nativeId);
          }
        };
      });
    }
    await page.goto(`${base}ui-audit/index.html?fixture=search-lazy-fold&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-audit-open-search]");

    const searchFor = async (query) => {
      await page.evaluate(() => {
        const s = document.querySelector("[data-audit-scroller]");
        s.scrollTop = s.scrollHeight;
      });
      const input = page.locator("input[data-session-search-input]");
      if ((await input.count()) === 0) await page.click("[data-audit-open-search]");
      await input.fill(query);
      await input.press("Enter");
    };

    const waitForLanded = async (needle, rowTi, requireStepGroup) => {
      await page
        .waitForFunction(
          ({ needle, rowTi, requireStepGroup }) => {
            const scroller = document.querySelector("[data-audit-scroller]");
            const row = document.querySelector(`[data-ti="${rowTi}"]`);
            if (!scroller || !row) return false;
            if (requireStepGroup) {
              const sg = document.querySelector("details[data-step-group]");
              if (!sg || !sg.open) return false;
            }
            const inner = row.querySelector("details");
            if (!inner || !inner.open) return false;
            const activeSet = CSS.highlights?.get("rh-search-active");
            const highlighted = activeSet ? [...activeSet].some((r) => r.toString().includes(needle)) : false;
            if (!highlighted) return false;
            const scrollerRect = scroller.getBoundingClientRect();
            const scrollerCenter = (scrollerRect.top + scrollerRect.bottom) / 2;
            const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
            for (let n = walker.nextNode(); n; n = walker.nextNode()) {
              const idx = n.data.indexOf(needle);
              if (idx >= 0) {
                const range = document.createRange();
                range.setStart(n, idx);
                range.setEnd(n, idx + needle.length);
                const r = range.getBoundingClientRect();
                const inViewport = r.height > 0 && r.top >= scrollerRect.top - 2 && r.bottom <= scrollerRect.bottom + 2;
                const centerOffset = Math.abs((r.top + r.bottom) / 2 - scrollerCenter);
                return inViewport && centerOffset <= 60;
              }
            }
            return false;
          },
          { needle, rowTi, requireStepGroup },
          { polling: 50, timeout: 3000 },
        )
        .catch(() => undefined);
    };

    await searchFor("AUDIT_SINGLE_LAYER_NEEDLE");
    await waitForLanded("AUDIT_SINGLE_LAYER_NEEDLE", 25, false);
    const single = await inspectHit(page, "AUDIT_SINGLE_LAYER_NEEDLE", 25);
    if (!single.innerDetailsOpen || !single.foundText || !single.inViewport || single.centerOffsetPx === null || single.centerOffsetPx > 60 || !single.activeHighlighted) {
      failures.push({ theme, viewport: view.name, fixture: "search-lazy-fold", id: `search-lazy-fold.${mode}.single`, actual: single, expected: "expanded, centered <=60px in viewport, rh-search-active highlighted" });
    }

    await searchFor("AUDIT_TWO_LAYER_NEEDLE");
    await waitForLanded("AUDIT_TWO_LAYER_NEEDLE", 32, true);
    const nested = await inspectHit(page, "AUDIT_TWO_LAYER_NEEDLE", 32);
    if (!nested.stepGroupOpen || !nested.innerDetailsOpen || !nested.foundText || !nested.inViewport || nested.centerOffsetPx === null || nested.centerOffsetPx > 60 || !nested.activeHighlighted) {
      failures.push({ theme, viewport: view.name, fixture: "search-lazy-fold", id: `search-lazy-fold.${mode}.nested`, actual: nested, expected: "StepGroup + inner ToolLine expanded, centered <=60px in viewport, rh-search-active highlighted" });
    }

    await searchFor("AUDIT_MANUAL_NEEDLE");
    await page
      .waitForFunction(
        () => [...(CSS.highlights?.get("rh-search-active") ?? [])].some((r) => r.toString().includes("AUDIT_MANUAL_NEEDLE")),
        undefined,
        { polling: 50, timeout: 3000 },
      )
      .catch(() => undefined);
    const beforeManualHits = await page.evaluate(() => CSS.highlights?.get("rh-search-hit")?.size ?? 0);
    await page.locator('[data-ti="40"] details > summary').click();
    await page
      .waitForFunction(() => (CSS.highlights?.get("rh-search-hit")?.size ?? 0) >= 1, undefined, { polling: 50, timeout: 3000 })
      .catch(() => undefined);
    const afterManualHits = await page.evaluate(() => CSS.highlights?.get("rh-search-hit")?.size ?? 0);
    if (beforeManualHits !== 0 || afterManualHits < 1) {
      failures.push({ theme, viewport: view.name, fixture: "search-lazy-fold", id: `search-lazy-fold.${mode}.manual-expand`, actual: { beforeManualHits, afterManualHits }, expected: { beforeManualHits: 0, afterManualHits: ">=1" } });
    }
    results.push({ mode: `search-lazy-fold-${mode}`, theme, viewport: view.name, single, nested, beforeManualHits, afterManualHits });
    await page.close();
  };

  await runMode("normal", false);
  await runMode("raf-race", true);
}

/** The languages the composer's pickers are drawn in, and each one's names for the two controls: words about the control, so translated. */
const PICKER_NAMES = {
  en: { effort: "effort", permission: "permission" },
  "zh-CN": { effort: "推理强度", permission: "权限模式" },
};
/** What Turbo's row says it does, and how the transcript says it came on: Droppen's own words, in the page's language. */
const TURBO_HINT_WORDS = { en: "restarts agent, skips all prompts", "zh-CN": "重启 agent，跳过所有确认" };
const TURBO_ON_WORDS = { en: "Turbo on", "zh-CN": "Turbo 已开启" };
/**
 * What the pickers list, the same in every language: an effort rung and a
 * CLI's permission mode are the identifiers the CLI takes, an ACP agent's
 * modes the labels it published, and Turbo is "Turbo". None is translated:
 * the owner's call after #724 ("权限和模型的推理等级应该是不需要i18n 的").
 */
const AGY_EFFORT = "high";
const AGY_PERMISSION_LABELS = ["Default", "Accept edits", "Auto", "Plan", "Turbo"];
const CLAUDE_EFFORT = "high";
const CLAUDE_EFFORTS = ["low", "medium", "high", "xhigh", "max", "ultra"];
const CLAUDE_PERMISSIONS = ["default", "acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"];

/**
 * An ACP session's composer (`?fixture=acp-permission`), its permission picker
 * opened: the session in the agent's default and in Turbo. The picker's rows
 * keep the list's height and the list its width; Turbo is offered last, with
 * what it does beside its name, and a session in it draws the picker in the
 * danger colour, as a bypass does. In Turbo the transcript says the process
 * runs with the skip-all flag, in the danger colour too.
 *
 * Then a Claude Code session's (`&source=claude`): its effort and permission
 * pickers opened, and a bypass drawn in the danger colour. In English and in
 * Chinese, every row and every closed chip says the identifier itself.
 */
async function auditAcpPermission(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "acp-permission", id, actual, expected });
  const rowH = view.name === "desktop" ? 32 : 44;
  // The foot of the page, where the composer is and its lists open upward.
  const foot = { x: 0, y: view.height - 400, width: view.width, height: 400 };
  const chip = (name) => page.locator(`[data-audit-row="composer"] [role="combobox"][aria-label="${name}"]`);
  const closedOf = (trigger) => trigger.evaluate((el) => ({ text: el.textContent, signal: el.getAttribute("data-signal") }));
  // The list a chip opens, read whole: each row's name apart from the hint after it.
  const openList = async (trigger) => {
    await trigger.click();
    await page.waitForSelector('[role="listbox"] [role="option"]');
    await page.waitForTimeout(250);
    return page.evaluate(async () => {
      const list = [...document.querySelectorAll('[role="listbox"]')].at(-1);
      const rows = [...(list?.querySelectorAll('[role="option"]') ?? [])];
      const box = list?.getBoundingClientRect();
      const readArrows = () => {
        if (!list) return [];
        const b = list.getBoundingClientRect();
        const candidates = [
          ...list.querySelectorAll(':scope > [aria-hidden="true"]'),
          ...(list.parentElement ? list.parentElement.querySelectorAll(':scope > [aria-hidden="true"]') : []),
        ];
        return candidates
          .map((el) => {
            const r = el.getBoundingClientRect();
            if (r.width <= 4 || r.height <= 4) return null;
            return {
              top: +r.top.toFixed(1),
              bottom: +r.bottom.toFixed(1),
              left: +r.left.toFixed(1),
              right: +r.right.toFixed(1),
              inside: r.top >= b.top - 1 && r.bottom <= b.bottom + 1 && r.left >= b.left - 1 && r.right <= b.right + 1,
            };
          })
          .filter(Boolean);
      };
      const arrowsTop = readArrows();
      const options = rows.map((row) => {
        const text = row.textContent ?? "";
        const hintEl = row.querySelector("[data-option-hint]");
        const hint = hintEl?.textContent ?? null;
        const rowRect = row.getBoundingClientRect();
        const wrapped = hintEl ? getComputedStyle(hintEl).display === "block" : false;
        let hintClipped = false;
        let hintLines = 0;
        if (hintEl && wrapped) {
          const hr = hintEl.getBoundingClientRect();
          const lh = parseFloat(getComputedStyle(hintEl).lineHeight) || 16;
          hintLines = Math.round(hr.height / lh);
          hintClipped =
            hintEl.scrollHeight > hintEl.clientHeight + 1 ||
            hintEl.scrollWidth > hintEl.clientWidth + 1 ||
            (box ? hr.right > box.right + 1 : false);
        }
        return {
          text,
          label: hint && text.endsWith(hint) ? text.slice(0, -hint.length) : text,
          h: rowRect.height,
          hint,
          wrapped,
          hintLines,
          hintClipped,
        };
      });
      let lastVisibleAtTop = true;
      let lastReachable = true;
      let arrowsBottom = [];
      if (list && box && rows.length > 0) {
        const last = rows.at(-1);
        const lastTopRect = last.getBoundingClientRect();
        lastVisibleAtTop = lastTopRect.top >= box.top - 1 && lastTopRect.bottom <= box.bottom + 1;
        if (!lastVisibleAtTop && list.scrollHeight > list.clientHeight + 1) {
          const prevScroll = list.scrollTop;
          list.scrollTop = list.scrollHeight;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const lb = list.getBoundingClientRect();
          const lastBottomRect = last.getBoundingClientRect();
          lastReachable = lastBottomRect.top >= lb.top - 1 && lastBottomRect.bottom <= lb.bottom + 1;
          arrowsBottom = readArrows();
          list.scrollTop = prevScroll;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        } else {
          lastReachable = lastVisibleAtTop;
        }
      }
      return {
        options,
        popup: box
          ? {
              w: box.width,
              h: box.height,
              top: +box.top.toFixed(1),
              bottom: +box.bottom.toFixed(1),
              scrollHeight: list.scrollHeight,
              clientHeight: list.clientHeight,
            }
          : null,
        arrows: [...arrowsTop, ...arrowsBottom],
        lastVisibleAtTop,
        lastReachable,
      };
    });
  };
  const listShape = (open, where, { allowWrappedHints = false } = {}) => {
    for (const o of open.options) {
      if (allowWrappedHints && o.hint !== null) {
        const hasStatus =
          /^(In effect|Pending|Unavailable)( · |$)/.test(o.hint) || / · running commands finish$/.test(o.hint);
        const maxHintLines = hasStatus ? 3 : 2;
        const maxWrappedRowH = hasStatus ? 84 : 68;
        if (Math.round(o.h) < rowH || Math.round(o.h) > maxWrappedRowH) {
          fail("acp-permission.row-height", { ...where, ...o }, `${rowH}..${maxWrappedRowH}px (<= ${maxHintLines} hint lines)`);
        }
        if (o.hintLines > maxHintLines) {
          fail("acp-permission.hint-lines", { ...where, ...o }, `<= ${maxHintLines} hint lines`);
        }
        if (o.hintClipped) {
          fail("acp-permission.hint-clipped", { ...where, ...o }, "hint unclipped inside popup");
        }
      } else {
        if (o.wrapped) fail("acp-permission.unexpected-wrap", { ...where, ...o }, "single-line option row");
        if (Math.round(o.h) !== rowH) fail("acp-permission.row-height", { ...where, ...o }, `${rowH}px`);
      }
    }
    const maxW = allowWrappedHints ? 416.5 : 320.5;
    if (!open.popup || open.popup.w > maxW) {
      fail("acp-permission.popup-width", { ...where, popup: open.popup }, allowWrappedHints ? "<= 26rem" : "<= 20rem");
    }
    const badArrows = (open.arrows ?? []).filter((a) => !a.inside);
    if (badArrows.length > 0) {
      fail("acp-permission.scroll-arrow", { ...where, popup: open.popup, badArrows }, "scroll arrows contained inside popup");
    }
    if (!open.lastReachable) {
      fail("acp-permission.last-option-reachable", { ...where, popup: open.popup }, "last option reachable inside popup");
    }
    if (allowWrappedHints && !open.lastVisibleAtTop && open.popup && open.popup.h < 380) {
      fail("acp-permission.last-option-visible", { ...where, popup: open.popup }, "all built-in CLI permission options visible when viewport allows");
    }
  };
  const sameList = (id, open, expected, where) => {
    const labels = open.options.map((o) => o.label);
    if (labels.join("\n") !== expected.join("\n")) fail(id, { ...where, labels }, expected.join(", "));
  };
  for (const lang of Object.keys(PICKER_NAMES)) {
    const names = PICKER_NAMES[lang];
    const tag = lang === "en" ? "" : `-${lang}`;
    for (const permission of ["", "turbo"]) {
      const state = permission || "default";
      const where = { state, lang };
      await page.goto(`${base}ui-audit/index.html?fixture=acp-permission${permission ? `&permission=${permission}` : ""}&lang=${lang}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      const trigger = chip(names.permission);
      await trigger.waitFor();
      const closed = await closedOf(trigger);
      const effort = await closedOf(chip(names.effort));
      const trace = await page.evaluate(() => {
        const line = document.querySelector("[data-turbo]");
        return line ? { text: line.textContent, signal: line.getAttribute("data-signal"), color: getComputedStyle(line).color } : null;
      });
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      const open = await openList(trigger);
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-open-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      await page.keyboard.press("Escape");
      results.push({ mode: "acp-permission", state, lang, theme, viewport: view.name, closed, effort, open, trace });
      if (permission === "turbo" && (trace?.signal !== "danger" || !trace.text?.startsWith(TURBO_ON_WORDS[lang])))
        fail("acp-permission.trace", { ...where, trace }, `the "${TURBO_ON_WORDS[lang]}" line, in the danger colour`);
      listShape(open, where);
      sameList("acp-permission.agent-labels", open, AGY_PERMISSION_LABELS, where);
      const last = open.options.at(-1);
      if (last?.label !== "Turbo" || last.hint !== TURBO_HINT_WORDS[lang])
        fail("acp-permission.turbo-last", { ...where, last }, `"Turbo" last, saying "${TURBO_HINT_WORDS[lang]}"`);
      if (closed.text !== (permission === "turbo" ? "Turbo" : "Default"))
        fail("acp-permission.closed-label", { ...where, closed }, permission === "turbo" ? "Turbo" : "Default");
      if (effort.text !== AGY_EFFORT) fail("acp-permission.effort-label", { ...where, effort }, AGY_EFFORT);
      if ((closed.signal === "danger") !== (permission === "turbo"))
        fail("acp-permission.danger", { ...where, closed }, permission === "turbo" ? "the danger signal in Turbo" : "no danger signal");
    }
    for (const permission of ["plan", "bypassPermissions"]) {
      const state = `claude-${permission}`;
      const where = { state, lang };
      // Drawn afresh for each list: a select keeps its list mounted, hidden, once it has opened.
      const load = async () => {
        await page.goto(`${base}ui-audit/index.html?fixture=acp-permission&source=claude&permission=${permission}&lang=${lang}&theme=${theme}`);
        await page.evaluate(() => document.fonts.ready);
        await chip(names.permission).waitFor();
      };
      await load();
      const permissionChip = chip(names.permission);
      const effortChip = chip(names.effort);
      const effort = await closedOf(effortChip);
      const closed = await closedOf(permissionChip);
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      if (effort.text !== CLAUDE_EFFORT) fail("acp-permission.claude-effort-label", { ...where, effort }, CLAUDE_EFFORT);
      if (closed.text !== permission) fail("acp-permission.claude-permission-label", { ...where, closed }, permission);
      if ((closed.signal === "danger") !== (permission === "bypassPermissions"))
        fail("acp-permission.claude-danger", { ...where, closed }, permission === "bypassPermissions" ? "the danger signal for a bypass" : "no danger signal");
      if (permission !== "plan") {
        results.push({ mode: "acp-permission", state, lang, theme, viewport: view.name, closed, effort });
        continue;
      }
      const efforts = await openList(effortChip);
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-effort-open-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      await load();
      const permissions = await openList(permissionChip);
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-permission-open-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      await page.keyboard.press("Escape");
      results.push({ mode: "acp-permission", state, lang, theme, viewport: view.name, closed, effort, efforts, permissions });
      listShape(efforts, { ...where, picker: "effort" });
      listShape(permissions, { ...where, picker: "permission" }, { allowWrappedHints: true });
      sameList("acp-permission.claude-efforts", efforts, CLAUDE_EFFORTS, where);
      sameList("acp-permission.claude-permissions", permissions, CLAUDE_PERMISSIONS, where);
      if (efforts.options.some((o) => o.hint !== null))
        fail("acp-permission.claude-no-hints", where, "effort identifiers alone, nothing after them");
      if (permissions.options.some((o) => !o.hint))
        fail("acp-permission.claude-permission-hints", where, "every Claude permission mode carries a hint");
    }
  }
  // Short-viewport scroll-arrow & keyboard-navigation check (390×360 forces overflow
  // on the 6-item Claude permission list): arrows must appear inside the popup and
  // keyboard-highlighted rows must stay clear of both scroll arrows via scroll-padding.
  if (view.name === "mobile") {
    await page.setViewportSize({ width: 390, height: 360 });
    await page.goto(`${base}ui-audit/index.html?fixture=acp-permission&source=claude&permission=default&lang=en&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    const shortTrigger = chip(PICKER_NAMES.en.permission);
    await shortTrigger.waitFor();
    await shortTrigger.click();
    await page.waitForSelector('[role="listbox"] [role="option"]');
    await page.waitForTimeout(250);
    const readShortState = () =>
      page.evaluate(() => {
        const list = [...document.querySelectorAll('[role="listbox"]')].at(-1);
        if (!list) return null;
        const b = list.getBoundingClientRect();
        const midY = (b.top + b.bottom) / 2;
        const candidates = [
          ...list.querySelectorAll(':scope > [aria-hidden="true"]'),
          ...(list.parentElement ? list.parentElement.querySelectorAll(':scope > [aria-hidden="true"]') : []),
        ];
        const arrows = candidates
          .map((el) => {
            const r = el.getBoundingClientRect();
            if (r.width <= 4 || r.height <= 4) return null;
            return {
              edge: (r.top + r.bottom) / 2 < midY ? "top" : "bottom",
              top: +r.top.toFixed(1),
              bottom: +r.bottom.toFixed(1),
              left: +r.left.toFixed(1),
              right: +r.right.toFixed(1),
              inside: r.top >= b.top - 1 && r.bottom <= b.bottom + 1 && r.left >= b.left - 1 && r.right <= b.right + 1,
            };
          })
          .filter(Boolean);
        const hi = list.querySelector('[role="option"][data-highlighted]');
        const hr = hi ? hi.getBoundingClientRect() : null;
        return {
          popup: { top: +b.top.toFixed(1), bottom: +b.bottom.toFixed(1), h: +b.height.toFixed(1), scrollHeight: list.scrollHeight, clientHeight: list.clientHeight },
          arrows,
          highlighted: hr
            ? { text: (hi.textContent ?? "").slice(0, 24), top: +hr.top.toFixed(1), bottom: +hr.bottom.toFixed(1) }
            : null,
        };
      });
    const initial = await readShortState();
    const shortWhere = { state: "claude-default-short", viewport: "390x360" };
    if (!initial || initial.arrows.length === 0) {
      fail("acp-permission.short-viewport.arrow-present", initial, "at least one visible scroll arrow when the list overflows");
    } else if (initial.arrows.some((a) => !a.inside)) {
      fail("acp-permission.short-viewport.scroll-arrow", initial, "scroll arrows contained inside popup");
    }
    let sawScrollCoverCheck = false;
    for (const [step, key] of [
      ["down-1", "ArrowDown"],
      ["down-2", "ArrowDown"],
      ["down-3", "ArrowDown"],
      ["down-4", "ArrowDown"],
      ["down-5", "ArrowDown"],
      ["up-1", "ArrowUp"],
      ["up-2", "ArrowUp"],
      ["up-3", "ArrowUp"],
    ]) {
      await page.keyboard.press(key);
      await page.waitForTimeout(180);
      const snapState = await readShortState();
      if (!snapState) continue;
      if (snapState.arrows.some((a) => !a.inside)) {
        fail("acp-permission.short-viewport.scroll-arrow", { ...shortWhere, step, ...snapState }, "scroll arrows contained inside popup");
      }
      if (snapState.highlighted) {
        const { top, bottom } = snapState.highlighted;
        const { top: pTop, bottom: pBottom } = snapState.popup;
        const topArrow = snapState.arrows.find((a) => a.edge === "top" && a.inside);
        const bottomArrow = snapState.arrows.find((a) => a.edge === "bottom" && a.inside);
        if (topArrow || bottomArrow) sawScrollCoverCheck = true;
        const minTop = topArrow ? topArrow.bottom - 1 : pTop - 1;
        const maxBottom = bottomArrow ? bottomArrow.top + 1 : pBottom + 1;
        if (top < minTop || bottom > maxBottom) {
          fail(
            "acp-permission.short-viewport.highlighted-clear",
            { ...shortWhere, step, ...snapState, minTop, maxBottom },
            "keyboard-highlighted row clears both popup edges and visible scroll arrows",
          );
        }
      }
    }
    if (!sawScrollCoverCheck) {
      fail("acp-permission.short-viewport.arrow-present", shortWhere, "observed visible scroll arrow during keyboard navigation");
    }
    await page.keyboard.press("Escape");
    await page.setViewportSize({ width: view.width, height: view.height });
  }
  await page.close();
}

/**
 * Synthetic transcript tool-use rows (`?fixture=tool-use`): collapsed and
 * expanded StepGroups, MCP/Claude/Codex/ACP tool shapes, diff stats, durations,
 * failure/rejection/running/background states, and collapsible long output.
 * Runs V1–V5 (corners on the ladder and concentric, shadows from the tokens,
 * hairline borders, signal-gated colour) and overflow checks on both collapsed and expanded states.
 */
async function auditToolUse(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "tool-use", id, actual, expected });

  const inspect = async () => {
    const visuals = await inspectVisualInvariants(page);
    const details = await page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]") ?? document.body;
      const wrappedRows = [...root.querySelectorAll('[data-step-row="tool"] > summary, [data-step-row="thinking"] > summary')]
        .map((summary) => {
          const r = summary.getBoundingClientRect();
          return { text: (summary.textContent ?? "").trim().slice(0, 48), height: Math.round(r.height * 10) / 10 };
        })
        .filter((x) => x.height > 26);
      const stepGroupGeom = [...root.querySelectorAll("details[data-step-group][open]")]
        .map((group) => {
          const groupCaret = group.querySelector(":scope > summary [data-group-caret]");
          const groupLabel = group.querySelector(":scope > summary [data-group-label]");
          const guide = group.querySelector(":scope > [data-step-guide], :scope > div > [data-step-guide]");
          const rowCaret = group.querySelector("[data-step-row] [data-row-caret]");
          if (!groupCaret || !groupLabel || !guide || !rowCaret) return null;
          const gc = groupCaret.getBoundingClientRect();
          const gl = groupLabel.getBoundingClientRect();
          const gd = guide.getBoundingClientRect();
          const rc = rowCaret.getBoundingClientRect();
          const caretCenter = gc.left + gc.width / 2;
          return {
            caretCenter: Math.round(caretCenter * 10) / 10,
            guideLeft: Math.round(gd.left * 10) / 10,
            guideDelta: Math.round(Math.abs(gd.left - caretCenter) * 10) / 10,
            labelLeft: Math.round(gl.left * 10) / 10,
            rowCaretLeft: Math.round(rc.left * 10) / 10,
            alignDelta: Math.round(Math.abs(rc.left - gl.left) * 10) / 10,
            indent: Math.round((rc.left - gc.left) * 10) / 10,
          };
        })
        .filter(Boolean);
      const stepGroups = [...root.querySelectorAll("details[data-step-group]")].map((group) => {
        const st = getComputedStyle(group);
        const maxBorderW = Math.max(
          parseFloat(st.borderTopWidth) || 0,
          parseFloat(st.borderRightWidth) || 0,
          parseFloat(st.borderBottomWidth) || 0,
          parseFloat(st.borderLeftWidth) || 0,
        );
        return {
          open: group.open,
          maxBorderW,
          bg: st.backgroundColor,
          overflowX: st.overflowX,
          overflowY: st.overflowY,
        };
      });
      const stepDetails = [...root.querySelectorAll("[data-step-detail]")].map((detail) => {
        const borderViolations = [];
        for (const el of [detail, ...detail.querySelectorAll("*")]) {
          if (el.tagName === "IMG") continue;
          const est = getComputedStyle(el);
          const t = parseFloat(est.borderTopWidth) || 0;
          const r = parseFloat(est.borderRightWidth) || 0;
          const b = parseFloat(est.borderBottomWidth) || 0;
          const l = parseFloat(est.borderLeftWidth) || 0;
          if (el.hasAttribute("data-diff-gutter")) {
            if (t > 0 || b > 0 || l > 0 || r > 1.05) {
              borderViolations.push({ tag: el.tagName.toLowerCase(), attr: "data-diff-gutter", t, r, b, l });
            }
            continue;
          }
          if (t > 0 || r > 0 || b > 0 || l > 0) {
            borderViolations.push({
              tag: el.tagName.toLowerCase(),
              t,
              r,
              b,
              l,
              text: (el.textContent ?? "").trim().slice(0, 32),
            });
          }
        }
        const dr = detail.getBoundingClientRect();
        const row = detail.closest("[data-step-row]");
        const caret = row?.querySelector(":scope > summary [data-row-caret]");
        const caretLeft = caret ? caret.getBoundingClientRect().left : dr.left;
        return {
          borderViolations,
          overhangLeft: +(caretLeft - dr.left).toFixed(1),
        };
      });
      const detailCopyButtons = [...root.querySelectorAll('[data-step-detail] button[aria-label="copy"], [data-step-detail] button[aria-label="复制"]')].map((btn) => {
        const r = btn.getBoundingClientRect();
        return { w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
      });
      const expandOutputButtons = [...root.querySelectorAll("[data-step-detail] [data-expand-output]")].map((btn) => {
        const r = btn.getBoundingClientRect();
        const detail = btn.closest("[data-step-detail]");
        const dr = detail ? detail.getBoundingClientRect() : r;
        return { w: +r.width.toFixed(1), h: +r.height.toFixed(1), detailW: +dr.width.toFixed(1) };
      });
      const statusEdges = [...root.querySelectorAll("[data-step-status-edge]")].map((edge) => {
        const r = edge.getBoundingClientRect();
        return {
          signal: edge.getAttribute("data-signal"),
          w: +r.width.toFixed(1),
          h: +r.height.toFixed(1),
          bg: getComputedStyle(edge).backgroundColor,
        };
      });
      const collapsedPreviews = [...root.querySelectorAll("[data-collapsed-preview]")].map((pre) => {
        const st = getComputedStyle(pre);
        const r = pre.getBoundingClientRect();
        const lh = parseFloat(st.lineHeight) || 18;
        return {
          overflowY: st.overflowY,
          maskImage: st.maskImage || st.webkitMaskImage || "",
          height: +r.height.toFixed(1),
          maxExpected: +(14 * lh + 1.5).toFixed(1),
        };
      });
      return {
        height: Math.ceil(root.getBoundingClientRect().height),
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        wrappedRows,
        stepGroupGeom,
        stepGroups,
        stepDetails,
        detailCopyButtons,
        expandOutputButtons,
        statusEdges,
        collapsedPreviews,
      };
    });
    return { ...details, ...visuals };
  };

  const fitViewport = async () => {
    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 16) });
    await page.waitForTimeout(150);
  };

  for (const lang of ["en", "zh-CN"]) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=tool-use&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-fixture-root]");
    const expandedGroupSummary = page.locator('[data-audit-row="expanded-group"] details[data-step-group]:not([open]) > summary').first();
    if ((await expandedGroupSummary.count()) > 0) {
      await expandedGroupSummary.click();
      await page.waitForTimeout(100);
    }
    await fitViewport();
    const overview = await inspect();
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/tool-use${tag}-${theme}-${view.name}.png`, animations: "disabled" });
    results.push({ mode: "tool-use", state: "overview", lang, theme, viewport: view.name, ...overview });

    const where = { lang, state: "overview" };
    if (overview.overflow.doc > overview.overflow.win + 1) fail("tool-use.overflow", { ...where, ...overview.overflow }, "no horizontal overflow");
    if (overview.invalidRadiusShadow.length) fail("tool-use.radius-shadow", { ...where, items: overview.invalidRadiusShadow.slice(0, 5) }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
    if (overview.invalidBorderW.length) fail("tool-use.border-width", { ...where, items: overview.invalidBorderW.slice(0, 5) }, "V3: 1px borders (2px only for signals)");
    if (overview.invalidColor.length) fail("tool-use.color", { ...where, items: overview.invalidColor.slice(0, 5) }, "V4/V5: non-gray colour only inside signal/diff markers");
    if (overview.wrappedRows.length) fail("tool-use.single-line-row", { ...where, items: overview.wrappedRows.slice(0, 5) }, "every tool and thinking row stays single-line (height <= 26px)");
    if (overview.stepGroupGeom.length === 0) fail("tool-use.step-group-geom", { ...where, count: 0 }, "at least one open step group measured");
    for (const geom of overview.stepGroupGeom) {
      if (geom.guideDelta > 2) fail("tool-use.guide-under-caret", { ...where, geom }, "step-group vertical guide centered under group chevron (<= 2px)");
      if (geom.alignDelta > 2) fail("tool-use.row-caret-align", { ...where, geom }, "step row chevron left-aligned with group label (<= 2px)");
      if (geom.indent < 15 || geom.indent > 22) fail("tool-use.group-indent", { ...where, geom }, "step-group total indent within 16-20px (tolerance 15-22px)");
    }
    const badGroups = overview.stepGroups.filter(
      (g) => g.maxBorderW > 0 || g.bg === "rgba(0, 0, 0, 0)" || g.bg === "transparent" || g.overflowX !== "visible" || g.overflowY !== "visible",
    );
    if (overview.stepGroups.length === 0 || badGroups.length > 0) {
      fail("tool-use.group-flat", { ...where, badGroups, count: overview.stepGroups.length }, "StepGroups have 0px border, tonal bg-raised fill, and unclipped overflow");
    }
    const visibleFailedEdge = overview.statusEdges.some((e) => e.signal === "failed" && e.w >= 1.5 && e.h >= 12);
    if (!visibleFailedEdge) {
      fail("tool-use.status-edge", { ...where, statusEdges: overview.statusEdges }, "failed StepGroup displays visible 2px status edge");
    }

    if (lang === "en") {
      // Open representative rows: MCP legacy fallback (data-ti=100), Edit diff (data-ti=112), Failed Bash (data-ti=120), Long output standalone.
      for (const sel of [
        '[data-ti="100"] details > summary',
        '[data-ti="112"] details > summary',
        '[data-ti="120"] details > summary',
        '[data-tool-case="long-output"] details > summary',
      ]) {
        const loc = page.locator(sel).first();
        if ((await loc.count()) > 0) await loc.click();
      }
      await page.waitForTimeout(150);
      await fitViewport();
      const expanded = await inspect();
      await snap(page, { path: `${out}/tool-use-expanded-${theme}-${view.name}.png`, animations: "disabled" });
      results.push({ mode: "tool-use", state: "expanded", lang, theme, viewport: view.name, ...expanded });
      const whereExp = { lang, state: "expanded" };
      if (expanded.overflow.doc > expanded.overflow.win + 1) fail("tool-use.expanded-overflow", { ...whereExp, ...expanded.overflow }, "no horizontal overflow");
      if (expanded.invalidRadiusShadow.length) fail("tool-use.expanded-radius-shadow", { ...whereExp, items: expanded.invalidRadiusShadow.slice(0, 5) }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
      if (expanded.invalidBorderW.length) fail("tool-use.expanded-border-width", { ...whereExp, items: expanded.invalidBorderW.slice(0, 5) }, "V3: 1px borders (2px only for signals)");
      if (expanded.invalidColor.length) fail("tool-use.expanded-color", { ...whereExp, items: expanded.invalidColor.slice(0, 5) }, "V4/V5: non-gray colour only inside signal/diff markers");
      const badDetails = expanded.stepDetails.filter((d) => d.borderViolations.length > 0 || d.overhangLeft > 1);
      if (expanded.stepDetails.length === 0 || badDetails.length > 0) {
        fail("tool-use.detail-flat", { ...whereExp, badDetails, count: expanded.stepDetails.length }, "expanded step details and descendants have 0px border (except diff gutter hairline and images) and do not jut left past step caret");
      }
      const badCopyBtns = expanded.detailCopyButtons.filter((b) => b.h < 23.5);
      if (expanded.detailCopyButtons.length === 0 || badCopyBtns.length > 0) {
        fail("tool-use.copy-hit-target", { ...whereExp, badCopyBtns, count: expanded.detailCopyButtons.length }, "step detail copy buttons are at least 24px tall");
      }
      const badExpandBtns = expanded.expandOutputButtons.filter((b) => b.h < 23.5 || b.w < b.detailW - 2);
      if (expanded.expandOutputButtons.length === 0 || badExpandBtns.length > 0) {
        fail("tool-use.expand-hit-target", { ...whereExp, badExpandBtns, count: expanded.expandOutputButtons.length }, "Show all output button is full width and at least 24px tall");
      }
      const badPreviews = expanded.collapsedPreviews.filter(
        (p) => p.overflowY !== "hidden" || !p.maskImage.includes("linear-gradient") || p.height > p.maxExpected,
      );
      if (expanded.collapsedPreviews.length === 0 || badPreviews.length > 0) {
        fail("tool-use.preview-whole-lines", { ...whereExp, badPreviews, count: expanded.collapsedPreviews.length }, "collapsed long output clamps to 14 whole lines with fade and no half-line clipping");
      }

      // Interactive per-row hover & expand/collapse isolation on the mixed StepGroup (desktop fine pointer).
      if (view.name === "desktop") {
        const mixed = page.locator("[data-audit-mixed-steps]");
        const groupDetails = mixed.locator("details").first();
        const groupSummary = groupDetails.locator(":scope > summary");
        if (!(await groupDetails.evaluate((el) => el.open))) {
          await groupSummary.click();
          await page.waitForTimeout(100);
        }
        await fitViewport();

        const checkHoverOnly = async (targetKind, targetIndex, label) => {
          const target = mixed.locator(`[data-step-row="${targetKind}"] > summary`).nth(targetIndex);
          await target.hover();
          await page.waitForTimeout(50);
          const state = await page.evaluate(
            ({ kind, idx }) => {
              const root = document.querySelector("[data-audit-mixed-steps]");
              const rows = [...root.querySelectorAll("[data-step-row]")].map((row) => {
                const summary = row.querySelector(":scope > summary");
                const bg = summary ? getComputedStyle(summary).backgroundColor : "";
                const painted = bg !== "" && bg !== "rgba(0, 0, 0, 0)" && bg !== "transparent";
                return {
                  kind: row.getAttribute("data-step-row"),
                  open: row.tagName === "DETAILS" ? row.open : false,
                  cssHover: summary ? summary.matches(":hover") : false,
                  bg,
                  painted,
                };
              });
              const matchingKind = rows.filter((r) => r.kind === kind);
              const expected = matchingKind[idx] ?? null;
              return { rows, expected };
            },
            { kind: targetKind, idx: targetIndex },
          );
          const bad = state.rows.filter((r) =>
            r === state.expected
              ? !r.cssHover || !r.painted
              : r.cssHover || r.painted,
          );
          if (!state.expected || bad.length > 0) {
            fail("tool-use.mixed-hover-isolation", { label, expected: state.expected, bad }, "only the hovered row has :hover and bg-hover");
          }
        };

        await checkHoverOnly("thinking", 1, "thinking #2");
        await checkHoverOnly("thinking", 2, "thinking #3");
        await checkHoverOnly("tool", 1, "tool #2");

        // Click thinking #2 to expand; verify ONLY thinking #2 is open, then hover thinking #1.
        await mixed.locator('[data-step-row="thinking"] > summary').nth(1).click();
        await page.waitForTimeout(100);
        await fitViewport();
        const openRows = await page.evaluate(() => {
          const root = document.querySelector("[data-audit-mixed-steps]");
          return [...root.querySelectorAll("[data-step-row]")].map((row, i) => ({
            i,
            kind: row.getAttribute("data-step-row"),
            open: row.tagName === "DETAILS" ? row.open : false,
          }));
        });
        const openThinking = openRows.filter((r) => r.kind === "thinking").map((r) => r.open);
        const anyToolOpen = openRows.filter((r) => r.kind === "tool").some((r) => r.open);
        if (JSON.stringify(openThinking) !== JSON.stringify([false, true, false]) || anyToolOpen) {
          fail("tool-use.mixed-toggle-isolation", { openRows }, "only thinking #2 is open");
        }
        await checkHoverOnly("thinking", 0, "thinking #1 while #2 open");

        // Collapse and re-expand StepGroup, then hover thinking #2.
        await groupSummary.click();
        await page.waitForTimeout(100);
        await groupSummary.click();
        await page.waitForTimeout(100);
        await fitViewport();
        await checkHoverOnly("thinking", 1, "thinking #2 after collapse/re-expand");
      }
    }
  }
  await page.close();
}

/**
 * Messages from other sessions and Droppen's receipts (`?fixture=cross-session`),
 * flat and in bubbles: V1–V5 and no horizontal overflow over the whole
 * transcript, then a sender's card. On a desktop the name is a link, and
 * hovering it or giving it keyboard focus opens its card, which is named by
 * its title; a click follows the link. On a phone a tap on the name opens the
 * card — a dialog named by its title, with the way into the session — and
 * does not navigate. Escape closes it either way and gives focus back to the
 * name, and the card stays inside the viewport. A sender the list does not
 * have says so, and a list that is not live (`&stale=1`) says how current it
 * is. Outputs `cross-session-<theme>-<viewport>.png` and `cross-session-card-…`.
 */
async function auditCrossSession(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "cross-session", id, actual, expected });
  const desktop = view.name === "desktop";

  const inspect = async () => {
    const visuals = await inspectVisualInvariants(page, { extraSelectors: ["[data-session-card-popup]"] });
    const details = await page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]") ?? document.body;
      const queue = root.querySelector('[data-audit-row="peer-queue"]');
      const transcriptPeers = [...root.querySelectorAll("[data-peer-message]")].filter((m) => !queue?.contains(m));
      const queueDetails = queue ? [...queue.querySelectorAll("[data-receipt-details]")] : [];
      return {
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        userHeads: transcriptPeers.filter((m) => /\bUSER\b/.test(m.textContent ?? "")).length,
        peers: transcriptPeers.length,
        queuePeers: queue ? queue.querySelectorAll("[data-peer-message]").length : 0,
        queueReceipts: queue ? queue.querySelectorAll("[data-status-receipt]").length : 0,
        queueNotices: queue ? queue.querySelectorAll("[data-queue-notice]").length : 0,
        queueReceiptDetailsHidden: queueDetails.filter((el) => el.getBoundingClientRect().width < 8).length,
        peerBubbles: root.querySelectorAll("[data-peer-bubble]").length,
        links: root.querySelectorAll("a[data-session-name][href]").length,
      };
    });
    return { ...details, ...visuals };
  };
  const v = (where, x) => {
    if (x.overflow.doc > x.overflow.win + 1) fail("cross-session.overflow", { where, ...x.overflow }, "no horizontal overflow");
    if (x.invalidRadiusShadow.length) fail("cross-session.radius-shadow", { where, items: x.invalidRadiusShadow.slice(0, 5) }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
    if (x.invalidBorderW.length) fail("cross-session.border-width", { where, items: x.invalidBorderW.slice(0, 5) }, "V3: 1px borders (2px only for signals)");
    if (x.invalidColor.length) fail("cross-session.color", { where, items: x.invalidColor.slice(0, 5) }, "V4/V5: non-gray colour only inside signal markers");
  };
  const card = page.locator("[data-session-card-popup]");
  const openedCard = async (what) => {
    try {
      await card.first().waitFor({ state: "visible", timeout: 3000 });
      return true;
    } catch {
      fail(`cross-session.${what}-opens`, "no card", `${what} on a sender's name opens its card`);
      return false;
    }
  };
  const closedByEscape = async (what) => {
    await page.keyboard.press("Escape");
    try {
      await card.first().waitFor({ state: "hidden", timeout: 3000 });
    } catch {
      fail("cross-session.escape-closes", what, "Escape closes the card");
    }
  };
  // The card and the name it hangs from, with some of the transcript around them.
  const cardShot = async () => {
    const [a, b] = [await name.boundingBox(), await card.first().boundingBox()];
    const size = page.viewportSize();
    if (!a || !b || !size) return snap(page, { path: `${out}/cross-session-card-${theme}-${view.name}.png`, animations: "disabled" });
    const pad = 32;
    const x = Math.max(0, Math.min(a.x, b.x) - pad);
    const y = Math.max(0, Math.min(a.y, b.y) - pad);
    const right = Math.min(size.width, Math.max(a.x + a.width, b.x + b.width) + pad * 4);
    const bottom = Math.min(size.height, Math.max(a.y + a.height, b.y + b.height) + pad);
    return snap(page, { path: `${out}/cross-session-card-${theme}-${view.name}.png`, animations: "disabled", clip: { x, y, width: right - x, height: bottom - y } });
  };
  const inView = async (what) => {
    const box = await card.first().boundingBox();
    const size = page.viewportSize();
    if (!box || !size || box.x < 0 || box.y < 0 || box.x + box.width > size.width + 0.5 || box.y + box.height > size.height + 0.5) {
      fail("cross-session.card-in-view", { what, box, size }, "the card stays inside the viewport");
    }
  };

  await page.setViewportSize({ width: view.width, height: view.height });
  await page.goto(`${base}ui-audit/index.html?fixture=cross-session&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-fixture-root] [data-peer-message]");
  const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
  await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 16) });
  await page.waitForTimeout(150);
  const overview = await inspect();
  await snap(page, { path: `${out}/cross-session-${theme}-${view.name}.png`, animations: "disabled" });
  results.push({ mode: "cross-session", state: "overview", theme, viewport: view.name, ...overview });
  v("overview", overview);
  if (overview.userHeads) fail("cross-session.no-user-head", overview.userHeads, "no message from another session is signed USER");
  if (overview.peers < 6 || overview.peerBubbles < 3) fail("cross-session.rows", { peers: overview.peers, peerBubbles: overview.peerBubbles }, "every message from another session drawn, in its own bubble in the bubble style");
  if (overview.queuePeers < 2 || overview.queueReceipts < 2 || overview.queueNotices < 1) {
    fail(
      "cross-session.queue-rows",
      { queuePeers: overview.queuePeers, queueReceipts: overview.queueReceipts, queueNotices: overview.queueNotices },
      "queued cross-session messages, status receipts, and notices render in the queue section",
    );
  }
  if (overview.queueReceiptDetailsHidden > 0) {
    fail(
      "cross-session.queue-receipt-details",
      { hidden: overview.queueReceiptDetailsHidden },
      "queued status receipt facts stay visible beside long session names",
    );
  }

  // The card is measured where a reader meets it: the first message, in a viewport of the device's own height.
  await page.setViewportSize({ width: view.width, height: view.height });
  const name = page.locator('[data-audit-row="peer-flat"] [data-peer-message] [data-session-name]').first();
  const opened = () => page.evaluate(() => window.__opened ?? []);
  const named = async (what) => {
    const role = desktop ? "group" : "dialog";
    if ((await page.getByRole(role, { name: "Fix the parser's escape handling" }).count()) !== 1) {
      fail("cross-session.card-name", { what, role }, `the card is a ${role} named by its title`);
    }
  };
  const focusBack = async (what, el) => {
    if (!(await el.evaluate((e) => e === document.activeElement || e.contains(document.activeElement)))) {
      fail("cross-session.focus-returns", what, "Escape gives focus back to the name");
    }
  };
  await name.scrollIntoViewIfNeeded();
  if (desktop) {
    if ((await name.evaluate((e) => e.tagName)) !== "A" || !(await name.getAttribute("href"))) {
      fail("cross-session.name-is-link", await name.evaluate((e) => e.outerHTML.slice(0, 120)), "a sender's name is a link on a desktop");
    }
    await name.hover();
    if (await openedCard("hover")) {
      const said = await card.first().innerText();
      if (!/claude-opus-5/.test(said) || !/Fix the parser's escape handling/.test(said)) fail("cross-session.card-rows", said, "the card has the list's title and the peek's model");
      await named("hover");
      await inView("hover");
      v("card", await inspect());
      await cardShot();
      await closedByEscape("hover");
    }
    // Keyboard focus opens it too, without a pointer anywhere near.
    await page.mouse.move(view.width - 4, view.height - 4);
    await page.waitForTimeout(400);
    await page.keyboard.press("Shift");
    await name.focus();
    if (await openedCard("focus")) {
      await named("focus");
      await closedByEscape("focus");
      await focusBack("focus", name);
    }
    // A click follows the link (the view's way of opening a session).
    await name.click();
    if (!(await opened()).includes("claude/7d1e")) fail("cross-session.click-opens", await opened(), "a click on the name opens the session");
    await page.keyboard.press("Escape");
    await page.mouse.move(view.width - 4, view.height - 4);
    await page.waitForTimeout(400);
  } else {
    await name.tap();
    if (await openedCard("tap")) {
      if ((await page.locator("[data-session-card-popup] [data-session-open]").count()) === 0) fail("cross-session.tap-open-button", "none", "the tapped card offers the way into the session");
      if ((await opened()).length) fail("cross-session.tap-stays", await opened(), "a tap opens the card, not the session");
      await named("tap");
      await inView("tap");
      v("card", await inspect());
      await cardShot();
      await closedByEscape("tap");
      await focusBack("tap", name);
    }
  }
  // A sender the list does not have: shown by its envelope, and saying so.
  const unlisted = page.locator('[data-audit-row="peer-flat"] [data-peer-message] [data-session-name]').nth(2);
  await unlisted.scrollIntoViewIfNeeded();
  if (desktop) await unlisted.hover();
  else await unlisted.tap();
  if (await openedCard("unlisted")) {
    const said = await card.first().innerText();
    if (!/not in this device's session list/.test(said) || !/uds:\/tmp\/peer-3\.sock/.test(said)) fail("cross-session.unlisted-card", said, "a sender the list does not have is shown by its envelope, and says so");
    await closedByEscape("unlisted");
  }
  // A list that is not live says how current it is.
  await page.goto(`${base}ui-audit/index.html?fixture=cross-session&style=flat&stale=1&theme=${theme}`);
  await page.waitForSelector("[data-fixture-root] [data-peer-message]");
  const staleName = page.locator("[data-peer-message] [data-session-name]").first();
  if (desktop) await staleName.hover();
  else await staleName.tap();
  if (await openedCard("stale")) {
    if (!/as of /.test(await card.first().innerText())) fail("cross-session.stale-card", await card.first().innerText(), "a card from a list that is not live says how current it is");
    await closedByEscape("stale");
  }
  await page.close();
}

/**
 * A session's lines about the extra MCP servers it runs without
 * (`?fixture=mcp-notice`): each is a warning line in the page's language,
 * its corners on the ladder, 1px, coloured only as a signal, and nothing overflows. Outputs
 * `mcp-notice-<theme>-<viewport>.png`, and on a light desktop the same in
 * each language the app ships (`mcp-notice-<lang>-light-desktop.png`).
 */
async function auditMcpNotice(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "mcp-notice", id, actual, expected });
  const langs = theme === "light" && view.name === "desktop" ? ["en", "zh-CN", "zh-TW", "ja"] : ["en"];
  for (const lang of langs) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=mcp-notice&theme=${theme}&lang=${lang}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-fixture-root] [data-audit-row='mcp-bubble']");
    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 16) });
    await page.waitForTimeout(150);
    const x = await page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]") ?? document.body;
      const notices = [...root.querySelectorAll("[data-mcp-notice]")];
      return {
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        notices: notices.map((n) => ({ reason: n.getAttribute("data-mcp-notice"), signal: n.getAttribute("data-signal"), text: (n.textContent ?? "").trim() })),
      };
    });
    x.radiusShadow = (await inspectVisualInvariants(page)).invalidRadiusShadow;
    results.push({ mode: "mcp-notice", theme, viewport: view.name, lang, notices: x.notices.length });
    if (x.overflow.doc > x.overflow.win + 1) fail("mcp-notice.overflow", { lang, ...x.overflow }, "no horizontal overflow");
    if (x.radiusShadow.length) fail("mcp-notice.radius-shadow", { lang, items: x.radiusShadow.slice(0, 5) }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
    if (x.notices.length !== 4) fail("mcp-notice.count", { lang, count: x.notices.length }, "two notices in each transcript style");
    if (x.notices.some((n) => n.signal !== "warn")) fail("mcp-notice.signal", { lang, notices: x.notices }, "a notice is a warn signal");
    if (lang === "en" && x.notices.some((n) => !/example-/.test(n.text))) fail("mcp-notice.servers", x.notices, "each notice names its servers");
    const name = lang === "en" ? `mcp-notice-${theme}-${view.name}` : `mcp-notice-${lang}-${theme}-${view.name}`;
    await snap(page.locator("[data-fixture-root]"), { path: `${out}/${name}.png`, animations: "disabled" });
  }
  await page.close();
}

/**
 * Transcript image thumbnails across extreme aspect ratios (`?fixture=message-images`):
 * verifies real bounding boxes of the `<button>` frame and `<img>` inside user
 * messages, tool-result images, Markdown images, and delivery previews, plus
 * loading and failed placeholders.
 */
async function auditMessageImages(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "message-images", id, actual, expected });
  await page.setViewportSize({ width: view.width, height: view.height });
  await page.goto(`${base}ui-audit/index.html?fixture=message-images&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  // Wait for all loaded images (16 total across all sections), fallback, and pending placeholders.
  await page.waitForFunction(
    () => {
      const imgs = [...document.querySelectorAll("[data-fixture-root] img")];
      const fallback = document.querySelector('[data-audit-row="failed-and-pending"] [data-image-fallback]');
      const pending = document.querySelector('[data-audit-row="failed-and-pending"] [role="img"][aria-busy="true"]');
      const deliveryPending = document.querySelector('[data-audit-row="delivery-preview"] [role="img"][aria-busy="true"]');
      return imgs.length === 16 && imgs.every((img) => img.complete && img.naturalWidth > 0) && !!fallback && !!pending && !!deliveryPending;
    },
    undefined,
    { timeout: 10_000 },
  );
  const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
  if (tall > view.height) await page.setViewportSize({ width: view.width, height: tall + 16 });
  await page.waitForTimeout(150);

  const snapshot = await page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const inspectRow = (rowName) => {
      const section = document.querySelector(`[data-audit-row="${rowName}"]`);
      if (!section) return null;
      const sectionRect = rect(section);
      const thumbs = [...section.querySelectorAll("button")].filter((btn) => btn.querySelector("img")).map((btn) => {
        const img = btn.querySelector("img");
        const cs = getComputedStyle(img);
        const bw = parseFloat(cs.borderLeftWidth) + parseFloat(cs.borderRightWidth);
        const bh = parseFloat(cs.borderTopWidth) + parseFloat(cs.borderBottomWidth);
        const br = rect(btn);
        const ir = rect(img);
        const cap = btn.querySelector("span");
        return {
          alt: img.alt,
          naturalW: img.naturalWidth,
          naturalH: img.naturalHeight,
          button: br,
          img: ir,
          contentW: +(ir.w - bw).toFixed(1),
          contentH: +(ir.h - bh).toFixed(1),
          caption: cap
            ? { ...rect(cap), scrollW: cap.scrollWidth, clientW: cap.clientWidth }
            : null,
        };
      });
      const fallback = rect(section.querySelector("[data-image-fallback]"));
      const pending = rect(section.querySelector('[role="img"][aria-busy="true"]'));
      return { sectionRect, thumbs, fallback, pending };
    };
    return {
      rows: {
        "two-mixed": inspectRow("two-mixed"),
        "single-wide": inspectRow("single-wide"),
        "single-tall": inspectRow("single-tall"),
        "three-mixed": inspectRow("three-mixed"),
        "failed-and-pending": inspectRow("failed-and-pending"),
        "tool-result-images": inspectRow("tool-result-images"),
        "markdown-images": inspectRow("markdown-images"),
        "delivery-preview": inspectRow("delivery-preview"),
      },
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });

  await snap(page.locator("[data-fixture-root]"), { path: `${out}/message-images-${theme}-${view.name}.png`, animations: "disabled" });
  results.push({ mode: "message-images", theme, viewport: view.name, ...snapshot });

  if (snapshot.overflow.doc > snapshot.overflow.win + 1) {
    fail("message-images.overflow", snapshot.overflow, "no horizontal overflow");
  }

  // User messages and tool-result images: frame must tightly hug each image
  // (no stretched width or height), stay within 240x160, preserve aspect ratio,
  // and keep siblings adjacent without giant empty gaps.
  for (const rowName of ["two-mixed", "single-wide", "single-tall", "three-mixed", "tool-result-images"]) {
    const row = snapshot.rows[rowName];
    if (!row || row.thumbs.length === 0) {
      fail(`message-images.${rowName}.present`, row, "rendered thumbnail buttons");
      continue;
    }
    for (const thumb of row.thumbs) {
      const dw = Math.abs(thumb.button.w - thumb.img.w);
      const dh = Math.abs(thumb.button.h - thumb.img.h);
      if (dw > 1.5 || dh > 1.5) {
        fail(
          `message-images.${rowName}.frame-hug`,
          { alt: thumb.alt, button: thumb.button, img: thumb.img, dw: +dw.toFixed(1), dh: +dh.toFixed(1) },
          "button frame matches image bounding box within 1.5px",
        );
      }
      if (thumb.img.w > Math.min(240, view.width) + 1.5 || thumb.img.h > 160 + 1.5 || thumb.img.w < 10 || thumb.img.h < 10) {
        fail(
          `message-images.${rowName}.bounds`,
          { alt: thumb.alt, img: thumb.img },
          "image within 240x160 thumbnail bounds and visible",
        );
      }
      const natRatio = thumb.naturalW / thumb.naturalH;
      const curRatio = thumb.contentW / thumb.contentH;
      if (Math.abs(curRatio / natRatio - 1) > 0.06) {
        fail(
          `message-images.${rowName}.aspect`,
          { alt: thumb.alt, natRatio: +natRatio.toFixed(3), curRatio: +curRatio.toFixed(3), img: thumb.img },
          "image preserves intrinsic aspect ratio",
        );
      }
      if (thumb.button.x < -0.5 || thumb.button.x + thumb.button.w > view.width + 1) {
        fail(
          `message-images.${rowName}.in-viewport`,
          { alt: thumb.alt, button: thumb.button, width: view.width },
          "thumbnail stays inside viewport",
        );
      }
    }
    // Adjacent thumbnails on the same row should sit gap-1.5 (~6px) apart, not pushed far right.
    for (let i = 1; i < row.thumbs.length; i++) {
      const prev = row.thumbs[i - 1];
      const curr = row.thumbs[i];
      const sameLine = Math.min(prev.button.y + prev.button.h, curr.button.y + curr.button.h) > Math.max(prev.button.y, curr.button.y);
      if (sameLine) {
        const gap = +(curr.img.x - (prev.img.x + prev.img.w)).toFixed(1);
        if (gap < 2 || gap > 12) {
          fail(
            `message-images.${rowName}.sibling-gap`,
            { prev: prev.img, curr: curr.img, gap },
            "adjacent images on the same row stay ~6px apart",
          );
        }
      }
    }
  }

  // Failed + pending + loaded row: fallback and pending placeholders must not stretch to 160px tall.
  const fp = snapshot.rows["failed-and-pending"];
  if (!fp?.fallback || fp.fallback.h > 48 || fp.fallback.h < 16) {
    fail("message-images.failed-height", fp?.fallback, "compact fallback card height (16..48px)");
  }
  if (!fp?.pending || fp.pending.h > 110 || fp.pending.h < 70 || fp.pending.w > 240 || fp.pending.w < 100) {
    fail("message-images.pending-size", fp?.pending, "bounded pending placeholder (~160x96)");
  }
  for (const thumb of fp?.thumbs ?? []) {
    if (Math.abs(thumb.button.w - thumb.img.w) > 1.5 || Math.abs(thumb.button.h - thumb.img.h) > 1.5) {
      fail("message-images.failed-and-pending.frame-hug", thumb, "loaded sibling frame hugs image");
    }
  }

  // Markdown images (with caption): images stay within 384x240 and long desktop
  // captions keep their original paragraph width without premature 384px truncation.
  const md = snapshot.rows["markdown-images"];
  for (const thumb of md?.thumbs ?? []) {
    const maxW = Math.min(384, view.width) + 1.5;
    if (thumb.img.w > maxW || thumb.img.h > 240 + 1.5 || thumb.img.w < 10 || thumb.img.h < 10) {
      fail("message-images.markdown.bounds", thumb, `image within ${maxW}x240`);
    }
    const natRatio = thumb.naturalW / thumb.naturalH;
    const curRatio = thumb.contentW / thumb.contentH;
    if (Math.abs(curRatio / natRatio - 1) > 0.06) {
      fail("message-images.markdown.aspect", { alt: thumb.alt, natRatio: +natRatio.toFixed(3), curRatio: +curRatio.toFixed(3) }, "markdown image preserves aspect ratio");
    }
  }
  const longCaption = md?.thumbs?.[0]?.caption;
  if (view.width >= 1000 && (!longCaption || longCaption.w <= 400 || longCaption.scrollW > longCaption.clientW + 1)) {
    fail("message-images.markdown.long-caption", longCaption, "long desktop markdown caption keeps full paragraph width (>400px) without 384px truncation");
  }

  // Delivery preview: first row has 3 loaded 40x40 square thumbnails; second row
  // has 1 pending placeholder beside 1 loaded 40x40 thumbnail (unchanged from main).
  const dp = snapshot.rows["delivery-preview"];
  if (!dp || dp.thumbs.length !== 4 || !dp.pending) {
    fail("message-images.delivery-preview.count", { thumbs: dp?.thumbs?.length, pending: dp?.pending }, "4 loaded thumbnails and 1 pending placeholder across the two delivery preview rows");
  }
  for (const thumb of dp?.thumbs?.slice(0, 3) ?? []) {
    if (Math.abs(thumb.img.w - 40) > 1.5 || Math.abs(thumb.img.h - 40) > 1.5 || Math.abs(thumb.button.w - 40) > 1.5 || Math.abs(thumb.button.h - 40) > 1.5) {
      fail("message-images.delivery-preview.size", thumb, "40x40 square thumbnail tightly hugged by button");
    }
  }
  const mixedLoaded = dp?.thumbs?.[3];
  if (!mixedLoaded || Math.abs(mixedLoaded.img.w - 40) > 1.5 || Math.abs(mixedLoaded.img.h - 40) > 1.5) {
    fail("message-images.delivery-preview.mixed-loaded", mixedLoaded, "loaded thumbnail in mixed-loading delivery preview stays 40x40");
  }
  if (mixedLoaded && dp?.pending) {
    const topDiff = Math.abs(mixedLoaded.button.y - dp.pending.y);
    const heightDiff = Math.abs(mixedLoaded.button.h - dp.pending.h);
    const imgCenterY = mixedLoaded.img.y + mixedLoaded.img.h / 2;
    const pendingCenterY = dp.pending.y + dp.pending.h / 2;
    const centerDiff = Math.abs(imgCenterY - pendingCenterY);
    if (topDiff > 1.5 || heightDiff > 1.5 || centerDiff > 1.5) {
      fail(
        "message-images.delivery-preview.mixed-align",
        {
          button: mixedLoaded.button,
          img: mixedLoaded.img,
          pending: dp.pending,
          topDiff: +topDiff.toFixed(1),
          heightDiff: +heightDiff.toFixed(1),
          centerDiff: +centerDiff.toFixed(1),
        },
        "loaded button aligns top/height with pending placeholder and centers 40x40 image vertically within 1.5px",
      );
    }
  }

  await page.close();
}

/**
 * Nested composer layout geometry (`?fixture=composer`): verifies real rendered
 * Chromium dimensions for (1) 20 long-named attachments scrolling inside the
 * capped attachment strip without pushing the send button off-screen, and (2)
 * custom model ID input coexisting with adjacent toolbar controls without
 * bounding-box overlap or horizontal overflow.
 */
async function auditComposerLayout(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "composer", id, actual, expected });

  // 1. Attachment strip bounded scroll height with 20 long-named images.
  await page.goto(`${base}ui-audit/index.html?fixture=composer&view=session&scenario=attach&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-composer] textarea", { timeout: 5_000 });
  await page.evaluate(async () => {
    const inputs = [...document.querySelectorAll("[data-composer] input[type=file]")];
    const target = inputs[1] ?? inputs[0];
    if (!target) return;
    const transfer = new DataTransfer();
    for (let i = 0; i < 20; i++) {
      transfer.items.add(new File(["png"], `very-long-attachment-filename-segment-${i}.png`, { type: "image/png" }));
    }
    target.files = transfer.files;
    target.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await page.waitForFunction(() => document.querySelectorAll("[data-attachments-strip] > *").length >= 20, undefined, { timeout: 5_000 });
  await page.waitForTimeout(150);

  const attachMetrics = await page.evaluate(() => {
    const strip = document.querySelector("[data-attachments-strip]");
    const send = document.querySelector('[data-composer] button[data-variant="primary"]');
    const sRect = strip ? strip.getBoundingClientRect() : null;
    const sendRect = send ? send.getBoundingClientRect() : null;
    return {
      count: strip ? strip.children.length : 0,
      clientHeight: strip ? strip.clientHeight : 0,
      scrollHeight: strip ? strip.scrollHeight : 0,
      rectHeight: sRect ? +sRect.height.toFixed(1) : 0,
      sendBottom: sendRect ? +sendRect.bottom.toFixed(1) : null,
      viewportHeight: window.innerHeight,
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
  const maxStripHeight = view.width < 768 ? 114 : 130;
  if (attachMetrics.scrollHeight <= attachMetrics.clientHeight || attachMetrics.clientHeight > maxStripHeight) {
    fail(
      "composer.attachments.scroll-bounds",
      attachMetrics,
      `attachment strip scrolls internally (scrollHeight > clientHeight) and stays <= ${maxStripHeight}px tall`,
    );
  }
  if (attachMetrics.sendBottom === null || attachMetrics.sendBottom > attachMetrics.viewportHeight + 1) {
    fail("composer.attachments.send-visible", attachMetrics, "send button stays inside the viewport with 20 attachments");
  }
  if (attachMetrics.overflow.doc > attachMetrics.overflow.win + 1) {
    fail("composer.attachments.overflow", attachMetrics.overflow, "no horizontal overflow with 20 long-named attachments");
  }

  const measureToolbarGeometry = () =>
    page.evaluate(() => {
      const composer = document.querySelector("[data-composer]");
      const bar = document.querySelector("[data-composer-bar]");
      const boxRect = composer ? composer.getBoundingClientRect() : null;
      const isVisible = (el) => {
        if (el.getAttribute("aria-hidden") === "true") return false;
        const r = el.getBoundingClientRect();
        if (r.width <= 1.5 || r.height <= 1.5) return false;
        const s = getComputedStyle(el);
        return s.display !== "none" && s.visibility !== "hidden";
      };
      const controls = bar
        ? [...bar.querySelectorAll('button, input:not([type="file"])')].filter(isVisible).map((el) => {
            const r = el.getBoundingClientRect();
            return {
              tag: el.tagName,
              ariaLabel: el.getAttribute("aria-label") || "",
              label: el.getAttribute("aria-label") || el.getAttribute("title") || el.textContent?.trim() || "",
              left: +r.left.toFixed(1),
              right: +r.right.toFixed(1),
              top: +r.top.toFixed(1),
              bottom: +r.bottom.toFixed(1),
              width: +r.width.toFixed(1),
              height: +r.height.toFixed(1),
            };
          })
        : [];
      const modelTriggerEl = bar?.querySelector('[role="combobox"][aria-label="model"]') ?? null;
      const modelTrigRect = modelTriggerEl ? modelTriggerEl.getBoundingClientRect() : null;
      const modelSvgs = modelTriggerEl
        ? [...modelTriggerEl.querySelectorAll("svg")].map((svg) => {
            const r = svg.getBoundingClientRect();
            return {
              left: +r.left.toFixed(1),
              right: +r.right.toFixed(1),
              top: +r.top.toFixed(1),
              bottom: +r.bottom.toFixed(1),
              width: +r.width.toFixed(1),
              height: +r.height.toFixed(1),
            };
          })
        : [];
      const modelIconRect = modelSvgs[0] ?? null;
      const modelCaretRect = modelSvgs.length > 1 ? modelSvgs[modelSvgs.length - 1] : null;
      const modelIconsInsideTrigger = Boolean(
        modelTrigRect &&
          modelSvgs.length > 0 &&
          modelSvgs.every(
            (s) =>
              s.left >= modelTrigRect.left - 0.5 &&
              s.right <= modelTrigRect.right + 0.5 &&
              s.top >= modelTrigRect.top - 0.5 &&
              s.bottom <= modelTrigRect.bottom + 0.5,
          ),
      );
      const modelIconsOverlapSiblings = [];
      for (const svg of modelSvgs) {
        for (const ctrl of controls) {
          if (ctrl.ariaLabel === "model") continue;
          const sepX = svg.right <= ctrl.left + 1 || ctrl.right <= svg.left + 1;
          const sepY = svg.bottom <= ctrl.top + 1 || ctrl.bottom <= svg.top + 1;
          if (!sepX && !sepY) modelIconsOverlapSiblings.push({ svg, ctrl: ctrl.label });
        }
      }
      const modelMinIconCaretWidth = +((modelIconRect?.width ?? 0) + (modelCaretRect?.width ?? 0)).toFixed(1);
      const modelValueEl = modelTriggerEl?.querySelector("span.truncate") ?? modelTriggerEl?.querySelector("span") ?? null;
      const modelValue = modelValueEl
        ? {
            text: (modelValueEl.textContent ?? "").trim(),
            scrollWidth: modelValueEl.scrollWidth,
            clientWidth: modelValueEl.clientWidth,
            truncated: modelValueEl.scrollWidth > modelValueEl.clientWidth,
            iconVisible: Boolean(modelIconRect && modelIconRect.width >= 12 && modelIconRect.height >= 12),
            triggerWidth: modelTrigRect ? +modelTrigRect.width.toFixed(1) : 0,
            minIconCaretWidth: modelMinIconCaretWidth,
            iconsInsideTrigger: modelIconsInsideTrigger,
            iconsOverlapSiblings: modelIconsOverlapSiblings,
          }
        : null;
      const permTriggerEl = bar?.querySelector('[role="combobox"][aria-label^="permission"]') ?? null;
      const permValueEl = permTriggerEl?.querySelector("span.truncate") ?? permTriggerEl?.querySelector("span") ?? null;
      const permValueRect = permValueEl ? permValueEl.getBoundingClientRect() : null;
      const summaryTriggerEl = bar?.querySelector("[data-tray-summary]") ?? null;
      const summaryCaretEl = summaryTriggerEl?.querySelector("[data-summary-caret]") ?? null;
      const summaryCaretRect = summaryCaretEl ? summaryCaretEl.getBoundingClientRect() : null;
      const summaryCaretStyle = summaryCaretEl ? getComputedStyle(summaryCaretEl) : null;
      const overlaps = [];
      for (let i = 0; i < controls.length; i++) {
        for (let j = i + 1; j < controls.length; j++) {
          const a = controls[i];
          const b = controls[j];
          const sepX = a.right <= b.left + 1 || b.right <= a.left + 1;
          const sepY = a.bottom <= b.top + 1 || b.bottom <= a.top + 1;
          if (!sepX && !sepY) overlaps.push([a, b]);
        }
      }
      const clipped = boxRect
        ? controls.filter((c) => c.left < boxRect.left - 1 || c.right > boxRect.right + 1)
        : [];
      const modelCtrl = controls.find((c) => c.ariaLabel === "model") ?? null;
      const effortCtrl = controls.find((c) => c.ariaLabel === "effort") ?? null;
      const summaryCtrl = controls.find((c) => c.ariaLabel === "run details") ?? null;
      const permCtrl = controls.find((c) => c.ariaLabel === "permission" || c.ariaLabel.startsWith("permission:")) ?? null;
      const voiceCtrl = controls.find((c) => c.ariaLabel.toLowerCase().includes("voice")) ?? null;
      const sendCtrl = bar?.querySelector('button[data-variant="primary"]') ? controls.find((c) => c.label === (bar.querySelector('button[data-variant="primary"]')?.getAttribute("aria-label") ?? "")) ?? null : null;
      const tops = controls.map((c) => c.top);
      const singleRow = tops.length > 0 && Math.max(...tops) - Math.min(...tops) <= 1.5;
      return {
        barWidth: bar ? +bar.getBoundingClientRect().width.toFixed(1) : null,
        barHeight: bar ? +bar.getBoundingClientRect().height.toFixed(1) : null,
        barScrollWidth: bar?.scrollWidth ?? 0,
        barClientWidth: bar?.clientWidth ?? 0,
        barOverflow: bar ? bar.scrollWidth > bar.clientWidth : false,
        singleRow,
        controlsCount: controls.length,
        controls: controls.map((c) => ({ label: c.label, width: c.width, height: c.height, left: c.left, right: c.right, top: c.top })),
        hasCustomInput: controls.some((c) => c.tag === "INPUT"),
        chipHeights: { model: modelCtrl?.height ?? null, effort: effortCtrl?.height ?? null, summary: summaryCtrl?.height ?? null, permission: permCtrl?.height ?? null, voice: voiceCtrl?.height ?? null, send: sendCtrl?.height ?? null },
        permMeta: permTriggerEl
          ? {
              ariaLabel: permTriggerEl.getAttribute("aria-label") ?? "",
              title: permTriggerEl.getAttribute("title") ?? "",
              signal: permTriggerEl.getAttribute("data-signal") ?? null,
              width: permCtrl?.width ?? 0,
              labelVisible: Boolean(permValueRect && permValueRect.width > 2 && permValueRect.height > 2),
            }
          : null,
        summaryMeta: summaryTriggerEl
          ? {
              hasPopup: summaryTriggerEl.getAttribute("aria-haspopup") ?? null,
              width: summaryCtrl?.width ?? 0,
              caretVisible: Boolean(summaryCaretRect && summaryCaretRect.width > 1 && summaryCaretStyle?.display !== "none"),
            }
          : null,
        modelEffortSameRow: modelCtrl && effortCtrl ? Math.abs(modelCtrl.top - effortCtrl.top) <= 1.5 : null,
        effortSummaryOrder:
          effortCtrl && summaryCtrl
            ? { sameRow: Math.abs(effortCtrl.top - summaryCtrl.top) <= 1.5, afterEffort: effortCtrl.right <= summaryCtrl.left + 1 }
            : null,
        modelValue,
        overlaps,
        clipped,
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
      };
    });

  // 1b. Session long-paths: desktop (1440/1280) keeps full model name untruncated; mobile (390) expands from idle collapse, keeps summary beside effort, and truncates model cleanly without overflow.
  await page.goto(`${base}ui-audit/index.html?fixture=composer&view=session&scenario=long-paths&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  if (view.name === "mobile") {
    await page.waitForSelector("[data-composer] textarea", { timeout: 5_000 });
    await page.locator("[data-composer] textarea").click();
    await page.waitForTimeout(80);
  }
  await page.waitForFunction(
    () =>
      document.querySelector('[data-composer-bar] [role="combobox"][aria-label="model"]')?.textContent?.includes("Model Alpha Extended 2026"),
    { timeout: 5_000 },
  );
  const sessionLongMetrics = await measureToolbarGeometry();
  if (
    sessionLongMetrics.overlaps.length > 0 ||
    sessionLongMetrics.clipped.length > 0 ||
    sessionLongMetrics.barOverflow ||
    !sessionLongMetrics.modelValue ||
    (view.name === "desktop" && sessionLongMetrics.modelValue.truncated)
  ) {
    fail("composer.session-long-model.no-truncate", sessionLongMetrics, "session long-paths holds zero overlap/clip/bar-overflow (and desktop renders full model name untruncated)");
  }
  let sessionLong1280 = null;
  if (view.name === "desktop") {
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.waitForTimeout(50);
    sessionLong1280 = await measureToolbarGeometry();
    if (
      sessionLong1280.overlaps.length > 0 ||
      sessionLong1280.clipped.length > 0 ||
      !sessionLong1280.modelValue ||
      sessionLong1280.modelValue.truncated
    ) {
      fail("composer.session-long-model.no-truncate-1280", sessionLong1280, "session long-paths at 1280px renders full model name (scrollWidth <= clientWidth) without overlap or clip");
    }
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.waitForTimeout(50);
  }

  // 2. New-session full-load row (Agent + long model name + Effort + Permission + Mic + Send):
  //    verify 30px aligned chip heights, full untruncated model value at 1440/1280/390, zero overlap/clip,
  //    real Chromium Tab between the two native Selects, closed-trigger typeahead, and keyboard scroll-into-view.
  await page.goto(`${base}ui-audit/index.html?fixture=composer&view=new&scenario=long-paths&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector('[data-composer-bar] [role="combobox"][aria-label="model"]', { timeout: 5_000 });
  await page.waitForSelector('[data-composer-bar] [role="combobox"][aria-label="effort"]', { timeout: 5_000 });
  await page.waitForFunction(
    () =>
      document.querySelector('[data-composer-bar] [role="combobox"][aria-label="model"]')?.textContent?.includes("Model Alpha Extended 2026") &&
      document.querySelector('[data-composer-bar] [role="combobox"][aria-label="effort"]')?.textContent?.trim() === "xhigh",
    { timeout: 5_000 },
  );
  const fullLoadMetrics = await measureToolbarGeometry();
  if (
    fullLoadMetrics.overlaps.length > 0 ||
    fullLoadMetrics.clipped.length > 0 ||
    fullLoadMetrics.overflow.doc > fullLoadMetrics.overflow.win + 1 ||
    !fullLoadMetrics.modelEffortSameRow
  ) {
    fail("composer.full-load.no-overlap", fullLoadMetrics, "full-load new-session toolbar (Agent + long model + effort + permission + mic + send) keeps model & effort on one row with zero overlap/clip/overflow");
  }
  if (!fullLoadMetrics.modelValue || fullLoadMetrics.modelValue.truncated) {
    fail("composer.full-load.model-no-truncate", fullLoadMetrics, "full-load new-session renders full model name (scrollWidth <= clientWidth)");
  }
  let fullLoad1280 = null;
  if (view.name === "desktop") {
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.waitForTimeout(50);
    fullLoad1280 = await measureToolbarGeometry();
    if (
      fullLoad1280.overlaps.length > 0 ||
      fullLoad1280.clipped.length > 0 ||
      fullLoad1280.overflow.doc > fullLoad1280.overflow.win + 1 ||
      !fullLoad1280.modelEffortSameRow ||
      !fullLoad1280.modelValue ||
      fullLoad1280.modelValue.truncated
    ) {
      fail("composer.full-load.model-no-truncate-1280", fullLoad1280, "full-load new-session at 1280px renders full model name (scrollWidth <= clientWidth) on one row with effort and zero overlap/clip");
    }
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.waitForTimeout(50);
  }
  const { model: mH, effort: eH, permission: pH } = fullLoadMetrics.chipHeights;
  if (mH === null || eH === null || pH === null || Math.abs(mH - 30) > 1 || Math.abs(eH - 30) > 1 || Math.abs(pH - 30) > 1) {
    fail("composer.chips.aligned-height", fullLoadMetrics.chipHeights, "model, effort, and permission chips all measure 30px (h-7.5)");
  }

  // Real browser Tab / Shift+Tab between the two independent native Base UI Select triggers.
  const modelBtn = page.locator('[data-composer-bar] [role="combobox"][aria-label="model"]');
  await modelBtn.focus();
  await page.waitForTimeout(50);
  const tabFlow = {};
  tabFlow.startAria = await page.evaluate(() => document.activeElement?.getAttribute("aria-label") ?? null);
  await page.keyboard.press("Tab");
  await page.waitForTimeout(60);
  tabFlow.afterTabAria = await page.evaluate(() => document.activeElement?.getAttribute("aria-label") ?? null);
  // Closed-trigger typeahead directly commits effort while both chips coexist ("xhigh" -> "m" -> "max").
  await page.keyboard.press("m");
  await page.waitForTimeout(80);
  tabFlow.closedEffortAfterM = await page.evaluate(() => document.activeElement?.textContent?.trim() ?? null);
  await page.keyboard.press("Shift+Tab");
  await page.waitForTimeout(60);
  tabFlow.afterShiftTabAria = await page.evaluate(() => document.activeElement?.getAttribute("aria-label") ?? null);
  if (
    tabFlow.startAria !== "model" ||
    tabFlow.afterTabAria !== "effort" ||
    tabFlow.closedEffortAfterM !== "max" ||
    tabFlow.afterShiftTabAria !== "model"
  ) {
    fail("composer.model-picker.tab-flow", tabFlow, "real Tab moves model -> effort (closed m commits max) -> Shift+Tab -> model");
  }

  // Verify End and letter typeahead scroll the focused option into the visible viewport when the native Select popup scrolls.
  await page.keyboard.press("ArrowDown");
  await page.waitForSelector('[role="listbox"] [role="option"]', { timeout: 5_000 });
  await page.waitForTimeout(100);
  await page.evaluate(() => {
    const pop = [...document.querySelectorAll('[role="listbox"]')].find((el) => !el.closest("[hidden]"));
    if (pop) {
      pop.style.maxHeight = "72px";
      pop.style.overflowY = "auto";
    }
  });
  const readScroll = () =>
    page.evaluate(() => {
      const pop = [...document.querySelectorAll('[role="listbox"]')].find((el) => !el.closest("[hidden]"));
      const active = document.activeElement;
      if (!pop || !active) return null;
      const pr = pop.getBoundingClientRect();
      const ar = active.getBoundingClientRect();
      return {
        text: active.textContent?.trim() ?? "",
        scrollTop: Math.round(pop.scrollTop),
        inView: ar.top >= pr.top - 1 && ar.bottom <= pr.bottom + 1,
      };
    });
  await page.keyboard.press("End");
  await page.waitForTimeout(100);
  const endScroll = await readScroll();
  await page.keyboard.press("Home");
  await page.waitForTimeout(80);
  await page.keyboard.press("c");
  await page.waitForTimeout(100);
  const typeaheadScroll = await readScroll();
  if (!endScroll || endScroll.scrollTop <= 0 || !endScroll.inView || !typeaheadScroll || typeaheadScroll.scrollTop <= 0 || !typeaheadScroll.inView) {
    fail("composer.model-picker.keyboard-scroll", { endScroll, typeaheadScroll }, "End and typeahead scroll the focused option into the visible Select popup viewport");
  }
  // The low height was for the scrolling alone, and the same element opens again below. Left on, the last
  // option is out of view there: the click scrolls the whole page to reach it, the list jumps back to its
  // place, and when that comes between the press and the release the option is not picked.
  await page.evaluate(() => {
    for (const pop of document.querySelectorAll('[role="listbox"]')) {
      pop.style.removeProperty("max-height");
      pop.style.removeProperty("overflow-y");
    }
  });
  await page.keyboard.press("Escape");
  await page.waitForFunction(() => [...document.querySelectorAll('[role="listbox"]')].every((el) => el.closest("[hidden]")), null, { timeout: 5_000 });

  // 3. New-session toolbar with custom model input open: zero overlap between any visible controls.
  await modelBtn.click();
  await page.waitForSelector('[role="listbox"]:visible [role="option"]', { timeout: 5_000 });
  await page.locator('[role="listbox"]:visible [role="option"]').last().click();
  await page.waitForSelector('input[aria-label="custom model id"]', { timeout: 5_000 });
  await page.locator('input[aria-label="custom model id"]').fill("custom-reasoning-v2");
  await page.waitForTimeout(100);

  const toolbarMetrics = await measureToolbarGeometry();
  results.push({ mode: "composer-layout", theme, viewport: view.name, attachMetrics, sessionLongMetrics, sessionLong1280, fullLoadMetrics, fullLoad1280, tabFlow, toolbarMetrics });
  if (!toolbarMetrics.hasCustomInput || toolbarMetrics.overlaps.length > 0 || toolbarMetrics.clipped.length > 0) {
    fail("composer.custom-model.no-overlap", toolbarMetrics, "custom model input and adjacent controls do not overlap or clip outside the composer card");
  }
  if (toolbarMetrics.overflow.doc > toolbarMetrics.overflow.win + 1) {
    fail("composer.custom-model.overflow", toolbarMetrics.overflow, "no horizontal overflow with custom model input open");
  }

  // 4. Existing session tray top bar: omits device/dir/branch/connection in wide and narrow views,
  //    keeps run-context readouts without overflow, and drops the connection section from the narrow summary popover.
  const measureTrayTop = () =>
    page.evaluate(() => {
      const tray = document.querySelector("[data-composer-tray]");
      const top = document.querySelector("[data-composer-tray-top]");
      const card = document.querySelector("[data-composer]");
      const rect = (el) => {
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return { left: +r.left.toFixed(1), right: +r.right.toFixed(1), top: +r.top.toFixed(1), bottom: +r.bottom.toFixed(1), width: +r.width.toFixed(1), height: +r.height.toFixed(1) };
      };
      const isVisible = (el) => {
        if (!el) return false;
        const r = el.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0) return false;
        const s = getComputedStyle(el);
        return s.display !== "none" && s.visibility !== "hidden";
      };
      const dev = document.querySelector('[data-composer-tray-top] [data-testid="device-picker"], [data-composer-tray-top] [data-tray-device]');
      const dir = document.querySelector('[data-composer-tray-top] [data-chip="directory"], [data-composer-tray-top] [data-tray-dir]');
      const branch = document.querySelector("[data-composer-tray-top] [data-tray-branch]");
      const latency = document.querySelector("[data-composer-tray-top] [data-tray-latency]");
      const rtt = document.querySelector("[data-composer-tray-top] [data-tray-rtt]");
      const extra = document.querySelector("[data-composer-tray-top] [data-tray-extra]");
      const summary = document.querySelector("[data-composer-tray-top] [data-tray-summary]");
      const barSummary = document.querySelector("[data-composer-bar] [data-tray-summary]");
      const visibleItems = [dev, latency, dir, branch, extra, summary].filter(isVisible).map((el) => ({
        role: el.getAttribute("data-testid") || el.getAttribute("data-chip") || [...el.attributes].find((a) => a.name.startsWith("data-tray-"))?.name || el.tagName,
        ...rect(el),
      }));
      const overlaps = [];
      for (let i = 0; i < visibleItems.length; i++) {
        for (let j = i + 1; j < visibleItems.length; j++) {
          const a = visibleItems[i];
          const b = visibleItems[j];
          if (!(a.right <= b.left + 1 || b.right <= a.left + 1 || a.bottom <= b.top + 1 || b.bottom <= a.top + 1)) {
            overlaps.push([a, b]);
          }
        }
      }
      const topRect = rect(top);
      const clipped = topRect ? visibleItems.filter((it) => it.left < topRect.left - 1 || it.right > topRect.right + 1) : [];
      const ts = tray ? getComputedStyle(tray) : null;
      return {
        hasTop: Boolean(top),
        topVisible: isVisible(top),
        trayRect: rect(tray),
        cardRect: rect(card),
        trayBorderTop: ts?.borderTopWidth ?? null,
        trayPadTop: ts?.paddingTop ?? null,
        topRect,
        topOverflow: top ? top.scrollWidth > top.clientWidth : false,
        topScrollWidth: top?.scrollWidth ?? 0,
        topClientWidth: top?.clientWidth ?? 0,
        docOverflow: document.documentElement.scrollWidth > window.innerWidth,
        counts: {
          device: document.querySelectorAll("[data-composer-tray-top] [data-tray-device]").length,
          dir: document.querySelectorAll("[data-composer-tray-top] [data-tray-dir]").length,
          branch: document.querySelectorAll("[data-composer-tray-top] [data-tray-branch]").length,
          latency: document.querySelectorAll("[data-composer-tray-top] [data-tray-latency]").length,
        },
        device: isVisible(dev) ? rect(dev) : null,
        dir: isVisible(dir) ? rect(dir) : null,
        dirText: isVisible(dir) ? (dir.textContent ?? "").trim() : null,
        latency: isVisible(latency) ? rect(latency) : null,
        rtt: isVisible(rtt)
          ? {
              ...rect(rtt),
              text: (rtt.textContent ?? "").trim(),
              overflow: rtt.scrollWidth > rtt.clientWidth,
            }
          : null,
        extra: isVisible(extra) ? rect(extra) : null,
        summary: isVisible(summary) ? rect(summary) : null,
        barSummary: isVisible(barSummary) ? rect(barSummary) : null,
        visibleCount: visibleItems.length,
        overlaps,
        clipped,
      };
    });

  await page.goto(`${base}ui-audit/index.html?fixture=composer&view=session&scenario=default&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-composer] textarea", { timeout: 5_000 });
  await page.waitForTimeout(150);
  const sessionTray = await measureTrayTop();
  if (
    sessionTray.counts.device !== 0 ||
    sessionTray.counts.dir !== 0 ||
    sessionTray.counts.branch !== 0 ||
    sessionTray.counts.latency !== 0
  ) {
    fail("composer.tray.session-omits-where", sessionTray.counts, "existing session tray omits device, directory, git branch, and connection status");
  }
  if (view.name === "mobile") {
    const mobileBar = await measureToolbarGeometry();
    if (
      sessionTray.topVisible ||
      !sessionTray.trayRect ||
      !sessionTray.cardRect ||
      Math.abs(sessionTray.trayRect.height - sessionTray.cardRect.height) > 0.5 ||
      sessionTray.trayBorderTop !== "0px" ||
      sessionTray.trayPadTop !== "0px" ||
      sessionTray.summary !== null ||
      !sessionTray.barSummary ||
      !mobileBar.singleRow ||
      !mobileBar.effortSummaryOrder?.sameRow ||
      !mobileBar.effortSummaryOrder?.afterEffort ||
      mobileBar.barOverflow ||
      mobileBar.overlaps.length > 0 ||
      mobileBar.clipped.length > 0
    ) {
      fail(
        "composer.tray.session-narrow-inline-summary",
        { sessionTray, mobileBar },
        "below 40rem existing session hides tray top bar (0px border/padding/height) and places summary chip inside [data-composer-bar] right after effort",
      );
    }
    const barSummaryLoc = page.locator("[data-composer-bar] [data-tray-summary]");
    await barSummaryLoc.click();
    await page.waitForSelector("[data-tray-summary-popover]", { timeout: 3_000 });
    await page.waitForTimeout(100);
    const popCheck = await page.evaluate(() => {
      const trig = document.querySelector("[data-composer-bar] [data-tray-summary]");
      const pop = document.querySelector("[data-tray-summary-popover]");
      const tr = trig?.getBoundingClientRect() ?? null;
      const pr = pop?.getBoundingClientRect() ?? null;
      return {
        sections: [...document.querySelectorAll("[data-tray-summary-popover] [data-summary-section]")].map((el) => el.getAttribute("data-summary-section") ?? ""),
        trigger: tr ? { top: +tr.top.toFixed(1), bottom: +tr.bottom.toFixed(1) } : null,
        popup: pr ? { left: +pr.left.toFixed(1), right: +pr.right.toFixed(1), top: +pr.top.toFixed(1), bottom: +pr.bottom.toFixed(1) } : null,
        vw: window.innerWidth,
      };
    });
    if (
      popCheck.sections.length === 0 ||
      popCheck.sections.includes("connection") ||
      !popCheck.sections.includes("context") ||
      !popCheck.popup ||
      !popCheck.trigger ||
      popCheck.popup.bottom > popCheck.trigger.top + 1 ||
      popCheck.popup.left < -0.5 ||
      popCheck.popup.right > popCheck.vw + 0.5
    ) {
      fail("composer.tray.session-summary-no-connection", popCheck, "existing session narrow summary popover opens upward within viewport and omits connection while keeping context/quota/checklist");
    }
    await page.keyboard.press("Escape");
    await page.waitForTimeout(100);

    // 4b. Mobile idle collapse + narrow squeeze check at 360, 375, 390, and 430.
    //     First verify collapsed idle state (44px single-row bar, Turbo danger shield, Mic visible, toolbar hidden+inert, V1-V5 clean),
    //     then click textarea to expand and assert single-row squeeze invariants.
    await page.goto(`${base}ui-audit/index.html?fixture=composer&view=session&scenario=squeeze&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-composer-collapsed] textarea", { timeout: 5_000 });
    await page.waitForTimeout(80);
    const collapsedVisuals = await inspectVisualInvariants(page, { only: "[data-composer], [data-collapsed-danger], [data-voice-button]" });
    const collapsedCheck = await page.evaluate(() => {
      const card = document.querySelector("[data-composer]");
      const bar = document.querySelector("[data-composer-bar]");
      const danger = document.querySelector("[data-collapsed-danger]");
      const voice = document.querySelector("[data-voice-button]");
      const cr = card?.getBoundingClientRect() ?? null;
      return {
        collapsed: card?.hasAttribute("data-composer-collapsed") ?? false,
        cardH: cr ? +cr.height.toFixed(1) : 0,
        barHidden: bar ? bar.hasAttribute("hidden") && getComputedStyle(bar).display === "none" : false,
        barInert: bar ? bar.inert : false,
        dangerSignal: danger?.getAttribute("data-signal") ?? null,
        dangerLabel: danger?.getAttribute("aria-label") ?? "",
        voiceCount: document.querySelectorAll("[data-voice-button]").length,
        voiceVisible: Boolean(voice && voice.getBoundingClientRect().width >= 29 && voice.getBoundingClientRect().height >= 29),
      };
    });
    if (
      !collapsedCheck.collapsed ||
      collapsedCheck.cardH > 46 ||
      collapsedCheck.cardH < 40 ||
      !collapsedCheck.barHidden ||
      !collapsedCheck.barInert ||
      collapsedCheck.dangerSignal !== "danger" ||
      !collapsedCheck.dangerLabel.includes("Turbo") ||
      collapsedCheck.voiceCount !== 1 ||
      !collapsedCheck.voiceVisible ||
      collapsedVisuals.invalidRadiusShadow.length > 0 ||
      collapsedVisuals.invalidColor.length > 0
    ) {
      fail("composer.mobile-idle-collapse", { collapsedCheck, collapsedVisuals }, "mobile idle existing session collapses to ~44px bar with hidden+inert toolbar, 1 visible mic button, Turbo danger shield, and V1-V5 compliance");
    }
    await page.locator("[data-composer] textarea").click();
    await page.waitForSelector("[data-composer-bar] [data-tray-summary]:visible", { timeout: 5_000 });
    for (const width of [360, 375, 390, 430]) {
      await page.setViewportSize({ width, height: view.height });
      await page.waitForTimeout(80);
      const sqTray = await measureTrayTop();
      const sqBar = await measureToolbarGeometry();
      const isCompact = width < 416; // tray container < 25rem (400px)
      if (
        sqTray.topVisible ||
        !sqTray.trayRect ||
        !sqTray.cardRect ||
        Math.abs(sqTray.trayRect.height - sqTray.cardRect.height) > 0.5 ||
        !sqBar.singleRow ||
        sqBar.barOverflow ||
        sqBar.overflow.doc > width + 1 ||
        sqBar.overlaps.length > 0 ||
        sqBar.clipped.length > 0 ||
        !sqBar.modelValue?.truncated ||
        !sqBar.modelValue?.iconVisible ||
        !sqBar.modelValue?.iconsInsideTrigger ||
        sqBar.modelValue.iconsOverlapSiblings.length > 0 ||
        sqBar.modelValue.triggerWidth < sqBar.modelValue.minIconCaretWidth + 8 ||
        !sqBar.effortSummaryOrder?.sameRow ||
        !sqBar.effortSummaryOrder?.afterEffort ||
        (sqBar.chipHeights.permission ?? 0) < 29 ||
        (sqBar.chipHeights.voice ?? 0) < 29 ||
        (sqBar.chipHeights.send ?? 0) < 29 ||
        !sqBar.permMeta?.ariaLabel.includes("Turbo") ||
        !sqBar.permMeta?.title.includes("Turbo") ||
        sqBar.permMeta?.signal !== "danger" ||
        sqBar.permMeta?.labelVisible === isCompact ||
        !sqBar.summaryMeta?.hasPopup ||
        sqBar.summaryMeta?.caretVisible === isCompact
      ) {
        fail(
          `composer.squeeze.${width}`,
          { sqTray, sqBar, isCompact },
          `at ${width}px squeeze: top bar 0px, single-row toolbar, scrollWidth <= clientWidth, model truncates first with visible icon, summary sits after effort (caret ${isCompact ? "hidden" : "visible"}), permission keeps full Turbo aria-label/title + danger signal (${isCompact ? "icon-only" : "full label"}), and Turbo/Mic/Send keep 30px targets with zero overlap`,
        );
      }
      if (width === 360) {
        // Verify icon-only permission trigger still opens its listbox on click.
        await page.locator('[data-composer-bar] [role="combobox"][aria-label^="permission"]').click();
        await page.waitForSelector('[role="listbox"]:visible [role="option"]', { timeout: 3_000 });
        await page.keyboard.press("Escape");
        await page.waitForTimeout(60);
      }
      if (width <= 390) {
        await page.locator("[data-composer-bar] [data-tray-summary]").click();
        await page.waitForSelector("[data-tray-summary-popover]", { timeout: 3_000 });
        await page.waitForTimeout(80);
        const sqPop = await page.evaluate(() => {
          const trig = document.querySelector("[data-composer-bar] [data-tray-summary]")?.getBoundingClientRect() ?? null;
          const pop = document.querySelector("[data-tray-summary-popover]")?.getBoundingClientRect() ?? null;
          return {
            vw: window.innerWidth,
            triggerTop: trig ? +trig.top.toFixed(1) : null,
            popup: pop ? { left: +pop.left.toFixed(1), right: +pop.right.toFixed(1), top: +pop.top.toFixed(1), bottom: +pop.bottom.toFixed(1) } : null,
          };
        });
        if (!sqPop.popup || sqPop.triggerTop === null || sqPop.popup.bottom > sqPop.triggerTop + 1 || sqPop.popup.left < -0.5 || sqPop.popup.right > width + 0.5) {
          fail(`composer.squeeze.popover-${width}`, sqPop, `at ${width}px summary popover opens upward and stays strictly inside viewport`);
        }
        await page.keyboard.press("Escape");
        await page.waitForTimeout(60);
      }
    }
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.waitForTimeout(50);

    // 4b-2. Ultra-narrow mobile 50/50 split pane (195px inside 390px phone): left controls wrap cleanly with zero overlap and model icon+caret strictly inside model trigger.
    await page.goto(`${base}ui-audit/index.html?fixture=composer&view=session&scenario=squeeze&paneWidth=195&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-composer] textarea", { timeout: 5_000 });
    await page.locator("[data-composer] textarea").click();
    await page.waitForSelector("[data-composer-bar] [data-tray-summary]:visible", { timeout: 5_000 });
    await page.waitForTimeout(80);
    const pane195Tray = await measureTrayTop();
    const pane195Bar = await measureToolbarGeometry();
    if (
      pane195Tray.topVisible ||
      pane195Bar.barOverflow ||
      pane195Bar.overlaps.length > 0 ||
      pane195Bar.clipped.length > 0 ||
      !pane195Bar.modelValue?.iconVisible ||
      !pane195Bar.modelValue?.iconsInsideTrigger ||
      pane195Bar.modelValue.iconsOverlapSiblings.length > 0 ||
      pane195Bar.modelValue.triggerWidth < pane195Bar.modelValue.minIconCaretWidth + 8 ||
      (pane195Bar.chipHeights.permission ?? 0) < 29 ||
      (pane195Bar.chipHeights.voice ?? 0) < 29 ||
      (pane195Bar.chipHeights.send ?? 0) < 29
    ) {
      fail("composer.squeeze.pane-195", { pane195Tray, pane195Bar }, "at 195px mobile split pane: zero overlap/clip/overflow, model trigger holds icon+caret inside its own bounds without touching siblings");
    }
  } else {
    if (!sessionTray.topVisible || sessionTray.barSummary !== null || sessionTray.visibleCount === 0 || sessionTray.topOverflow || sessionTray.docOverflow || sessionTray.overlaps.length > 0 || sessionTray.clipped.length > 0) {
      fail("composer.tray.session-geometry", sessionTray, "existing session wide tray renders run status in top bar without overflow, overlap, clipping, or duplicate toolbar summary chip");
    }
    for (const width of [1280, 1225]) {
      await page.setViewportSize({ width, height: 800 });
      await page.waitForTimeout(50);
      const m = await measureTrayTop();
      if (!m.topVisible || m.barSummary !== null || m.topOverflow || m.docOverflow || m.overlaps.length > 0 || m.clipped.length > 0) {
        fail(`composer.tray.session-geometry-${width}`, m, `existing session tray at ${width}px has zero overflow, overlap, or clipping`);
      }
    }
    // 4c. Narrow desktop split pane (< 40rem = 520px inside 1440px viewport): top bar hides and summary moves after effort on one row.
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=composer&view=session&scenario=squeeze&paneWidth=520&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-composer-bar] [data-tray-summary]", { timeout: 5_000 });
    await page.waitForTimeout(100);
    const paneTray = await measureTrayTop();
    const paneBar = await measureToolbarGeometry();
    if (
      paneTray.topVisible ||
      !paneTray.trayRect ||
      !paneTray.cardRect ||
      Math.abs(paneTray.trayRect.height - paneTray.cardRect.height) > 0.5 ||
      !paneTray.barSummary ||
      !paneBar.singleRow ||
      !paneBar.permMeta?.labelVisible ||
      !paneBar.summaryMeta?.caretVisible ||
      !paneBar.effortSummaryOrder?.sameRow ||
      !paneBar.effortSummaryOrder?.afterEffort ||
      paneBar.barOverflow ||
      paneBar.overlaps.length > 0 ||
      paneBar.clipped.length > 0 ||
      !paneBar.modelValue?.iconVisible ||
      !paneBar.modelValue?.iconsInsideTrigger ||
      paneBar.modelValue.iconsOverlapSiblings.length > 0 ||
      paneBar.modelValue.triggerWidth < paneBar.modelValue.minIconCaretWidth + 8
    ) {
      fail("composer.tray.session-narrow-split-pane", { paneTray, paneBar }, "narrow (< 40rem, >= 25rem) desktop split pane hides tray top bar, moves summary chip after effort on a single row, and keeps permission label + summary caret");
    }

    // 4d. Ultra-narrow desktop split pane (240px inside 1440px viewport): left controls wrap cleanly with zero overlap and model icon+caret strictly inside model trigger.
    await page.goto(`${base}ui-audit/index.html?fixture=composer&view=session&scenario=squeeze&paneWidth=240&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-composer-bar] [data-tray-summary]", { timeout: 5_000 });
    await page.waitForTimeout(80);
    const pane240Tray = await measureTrayTop();
    const pane240Bar = await measureToolbarGeometry();
    if (
      pane240Tray.topVisible ||
      pane240Bar.barOverflow ||
      pane240Bar.overlaps.length > 0 ||
      pane240Bar.clipped.length > 0 ||
      !pane240Bar.modelValue?.iconVisible ||
      !pane240Bar.modelValue?.iconsInsideTrigger ||
      pane240Bar.modelValue.iconsOverlapSiblings.length > 0 ||
      pane240Bar.modelValue.triggerWidth < pane240Bar.modelValue.minIconCaretWidth + 8 ||
      (pane240Bar.chipHeights.permission ?? 0) < 29 ||
      (pane240Bar.chipHeights.voice ?? 0) < 29 ||
      (pane240Bar.chipHeights.send ?? 0) < 29
    ) {
      fail("composer.squeeze.pane-240", { pane240Tray, pane240Bar }, "at 240px desktop split pane: zero overlap/clip/overflow, model trigger holds icon+caret inside its own bounds without touching siblings");
    }
  }

  // 5. Existing session with no quota/context/checklist renders no tray top bar and zero empty shell height.
  await page.goto(`${base}ui-audit/index.html?fixture=composer&view=session&scenario=disabled&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-composer] textarea", { timeout: 5_000 });
  await page.waitForTimeout(150);
  const emptyTray = await measureTrayTop();
  if (
    emptyTray.hasTop ||
    !emptyTray.trayRect ||
    !emptyTray.cardRect ||
    Math.abs(emptyTray.trayRect.height - emptyTray.cardRect.height) > 0.5 ||
    emptyTray.trayBorderTop !== "0px" ||
    emptyTray.trayPadTop !== "0px"
  ) {
    fail("composer.tray.session-empty-collapsed", emptyTray, "empty existing session tray renders no [data-composer-tray-top] and adds 0px height/border/padding");
  }

  // 6. New-session tray top bar: keeps device + connection (left half, immediately after device) + directory,
  //    with strict scrollWidth <= clientWidth at 1440/1280/1225/672(40rem)/390 even with long names.
  await page.goto(`${base}ui-audit/index.html?fixture=composer&view=new&scenario=long-paths&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-composer-tray-top]", { timeout: 5_000 });
  await page.waitForTimeout(150);
  const checkNewWideTray = (m, label) => {
    const midX = m.topRect ? m.topRect.left + m.topRect.width / 2 : 0;
    const inLeftHalf = Boolean(m.latency && m.topRect && m.latency.left < midX);
    const afterDevice = Boolean(m.device && m.latency && m.device.right <= m.latency.left + 1);
    const beforeDir = Boolean(m.latency && m.dir && m.latency.right <= m.dir.left + 1);
    const rttWhole = Boolean(
      m.rtt &&
        m.latency &&
        m.rtt.text.includes("148 ms") &&
        !m.rtt.overflow &&
        m.rtt.right <= m.latency.right + 0.5,
    );
    const longDirSelected = m.dirText === "streaming-chunker-core";
    if (
      !m.device ||
      !m.latency ||
      !m.dir ||
      !inLeftHalf ||
      !afterDevice ||
      !beforeDir ||
      !rttWhole ||
      !longDirSelected ||
      m.topOverflow ||
      m.docOverflow ||
      m.overlaps.length > 0 ||
      m.clipped.length > 0
    ) {
      fail(
        `composer.tray.new-${label}`,
        { ...m, midX, inLeftHalf, afterDevice, beforeDir, rttWhole, longDirSelected },
        `new-session tray at ${label} places connection status in left half immediately after device selector, keeps latency ("148 ms") whole when relay name is long, selects long dir ("streaming-chunker-core"), and holds strict scrollWidth <= clientWidth with zero overlap/clip`,
      );
    }
  };
  if (view.name === "desktop") {
    checkNewWideTray(await measureTrayTop(), "1440");
    for (const width of [1280, 1225, 672]) {
      await page.setViewportSize({ width, height: 800 });
      await page.waitForTimeout(60);
      checkNewWideTray(await measureTrayTop(), String(width));
    }
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.waitForTimeout(50);
  } else {
    const newMobile = await measureTrayTop();
    if (
      !newMobile.device ||
      !newMobile.dir ||
      newMobile.dirText !== "streaming-chunker-core" ||
      !newMobile.summary ||
      newMobile.latency !== null ||
      newMobile.topOverflow ||
      newMobile.docOverflow ||
      newMobile.overlaps.length > 0 ||
      newMobile.clipped.length > 0
    ) {
      fail("composer.tray.new-390", newMobile, "new-session tray at 390px selects long dir (streaming-chunker-core), keeps device/dir/summary chip with zero overflow/overlap, and moves connection into summary chip");
    }
    await page.locator("[data-composer-tray-top] [data-tray-summary]").click();
    await page.waitForSelector("[data-tray-summary-popover]", { timeout: 3_000 });
    await page.waitForTimeout(100);
    const newSections = await page.evaluate(() =>
      [...document.querySelectorAll("[data-tray-summary-popover] [data-summary-section]")].map((el) => el.getAttribute("data-summary-section") ?? ""),
    );
    if (!newSections.includes("connection") || !newSections.includes("account")) {
      fail("composer.tray.new-390-summary", newSections, "new-session narrow summary popover keeps both connection and account sections");
    }
    await page.keyboard.press("Escape");
    await page.waitForTimeout(100);
  }

  await page.close();
}

/**
 * Transcript message cards, step cards/rows, and fenced code blocks with
 * concentric copy buttons (`?fixture=transcript-cards`): checks flat and
 * bubble layouts across themes and viewports for V1–V5 (including hovered copy
 * button concentricity and hovered last step row concentricity), non-empty
 * fallback header labels for language-less fences, wrapped unbreakable long
 * strings without horizontal overflow, and tightly hugged message images.
 */
async function auditTranscriptCards(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "transcript-cards", id, actual, expected });

  for (const style of ["flat", "bubble"]) {
    const where = { style };
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=transcript-cards&theme=${theme}${style === "bubble" ? "&style=bubble" : ""}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForFunction(
      () => {
        const imgs = [...document.querySelectorAll("[data-fixture-root] img")];
        return imgs.length === 2 && imgs.every((img) => img.complete && img.naturalWidth > 0);
      },
      undefined,
      { timeout: 10_000 },
    );
    // Before opening running-steps, verify collapsed live StepGroup carries a visible LiveDot
    // and running count, the trailing thinking row carries a LiveDot + surface highlight,
    // the trailing tool row displays live elapsed duration, and keyboard-focusing a StepGroup
    // summary exposes an unclipped 2px focus-visible outline.
    const runningStepsCheck = await page.evaluate(() => {
      const dot = document.querySelector('[data-audit-case="running-steps"] details[data-step-group]:not([open]) > summary [data-live]');
      const badge = document.querySelector('[data-audit-case="running-steps"] details[data-step-group]:not([open]) > summary [data-step-running]');
      const thinkingSummary = document.querySelector('[data-audit-case="running-steps"] [data-step-row="thinking"] > summary');
      const thinkingDot = thinkingSummary?.querySelector("[data-live]") ?? null;
      const thinkingSr = thinkingSummary?.querySelector(".sr-only")?.textContent?.trim() ?? "";
      const liveToolDuration = document.querySelector('[data-audit-case="running-steps"] [data-step-row="tool"] [data-live-duration]')?.textContent?.trim() ?? "";
      const dotRect = dot?.getBoundingClientRect() ?? null;
      const thinkingDotRect = thinkingDot?.getBoundingClientRect() ?? null;
      return {
        collapsedLiveDot: dotRect ? { w: +dotRect.width.toFixed(1), h: +dotRect.height.toFixed(1), bg: getComputedStyle(dot).backgroundColor } : null,
        runningBadgeText: badge?.textContent?.trim() ?? "",
        thinkingBg: thinkingSummary ? getComputedStyle(thinkingSummary).backgroundColor : null,
        thinkingDot: thinkingDotRect ? { w: +thinkingDotRect.width.toFixed(1), h: +thinkingDotRect.height.toFixed(1) } : null,
        thinkingSr,
        liveToolDuration,
      };
    });
    const collapsedLiveDot = runningStepsCheck.collapsedLiveDot;
    await page.keyboard.press("Tab");
    await page.waitForTimeout(40);
    const focusRing = await page.evaluate(() => {
      const el = document.activeElement;
      if (!el || el.tagName !== "SUMMARY" || !el.closest("details[data-step-group]")) return null;
      const st = getComputedStyle(el);
      const det = el.closest("details[data-step-group]");
      const dst = det ? getComputedStyle(det) : null;
      const r = el.getBoundingClientRect();
      const dr = det ? det.getBoundingClientRect() : r;
      return {
        focusVisible: el.matches(":focus-visible"),
        outlineWidth: st.outlineWidth,
        outlineStyle: st.outlineStyle,
        detailsOverflow: dst ? `${dst.overflowX}/${dst.overflowY}` : null,
        summaryW: +r.width.toFixed(1),
        detailsW: +dr.width.toFixed(1),
      };
    });
    await page.evaluate(() => {
      if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
    });

    for (const sel of [
      '[data-audit-case="expanded-steps"] details[data-step-group] > summary',
      '[data-audit-case="running-steps"] details[data-step-group] > summary',
    ]) {
      const loc = page.locator(sel).first();
      if ((await loc.count()) > 0) await loc.click();
    }
    await page.mouse.move(0, 0);
    await page.waitForTimeout(120);
    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 24) });
    await page.waitForTimeout(100);

    const resting = await inspectVisualInvariants(page);
    const measured = await page.evaluate(() => {
      const blocks = [...document.querySelectorAll("[data-code-block]")].map((block) => {
        const header = block.firstElementChild;
        const label = header?.querySelector("span")?.textContent?.trim() ?? "";
        const copy = block.querySelector("[data-code-copy]");
        const pre = block.querySelector("pre");
        const cs = copy ? getComputedStyle(copy) : null;
        return {
          label,
          copyBg: cs?.backgroundColor ?? null,
          copyRadius: cs?.borderTopRightRadius ?? null,
          blockOverflow: block.scrollWidth - block.clientWidth,
          preOverflow: pre ? pre.scrollWidth - pre.clientWidth : 0,
        };
      });
      const imgFrames = [...document.querySelectorAll('[data-audit-case="user-images"] button')]
        .filter((btn) => btn.querySelector("img"))
        .map((btn) => {
          const br = btn.getBoundingClientRect();
          const ir = btn.querySelector("img").getBoundingClientRect();
          return { dw: +(Math.abs(br.width - ir.width)).toFixed(1), dh: +(Math.abs(br.height - ir.height)).toFixed(1) };
        });
      const stepGroupGeom = [...document.querySelectorAll('[data-audit-case="expanded-steps"] details[data-step-group][open]')].flatMap((group) => {
        const groupCaret = group.querySelector(":scope > summary [data-group-caret]");
        const groupLabel = group.querySelector(":scope > summary [data-group-label]");
        const guide = group.querySelector(":scope > [data-step-guide], :scope > div > [data-step-guide]");
        if (!groupCaret || !groupLabel || !guide) return [];
        const gc = groupCaret.getBoundingClientRect();
        const gl = groupLabel.getBoundingClientRect();
        const gd = guide.getBoundingClientRect();
        const caretCenter = gc.left + gc.width / 2;
        return [...group.querySelectorAll("[data-step-row] [data-row-caret]")].map((rowCaret) => {
          const rc = rowCaret.getBoundingClientRect();
          return {
            caretCenter: Math.round(caretCenter * 10) / 10,
            guideLeft: Math.round(gd.left * 10) / 10,
            guideDelta: Math.round(Math.abs(gd.left - caretCenter) * 10) / 10,
            labelLeft: Math.round(gl.left * 10) / 10,
            rowCaretLeft: Math.round(rc.left * 10) / 10,
            alignDelta: Math.round(Math.abs(rc.left - gl.left) * 10) / 10,
            indent: Math.round((rc.left - gc.left) * 10) / 10,
          };
        });
      });
      const syntheticSignals = document.querySelectorAll('[data-audit-case="synthetic-notice"] [data-signal="warn"]').length;
      const stepGroups = [...document.querySelectorAll("details[data-step-group]")].map((group) => {
        const st = getComputedStyle(group);
        const maxBorderW = Math.max(
          parseFloat(st.borderTopWidth) || 0,
          parseFloat(st.borderRightWidth) || 0,
          parseFloat(st.borderBottomWidth) || 0,
          parseFloat(st.borderLeftWidth) || 0,
        );
        return {
          open: group.open,
          maxBorderW,
          bg: st.backgroundColor,
          overflowX: st.overflowX,
          overflowY: st.overflowY,
        };
      });
      const statusEdge = (() => {
        const edge = document.querySelector('[data-audit-case="collapsed-steps"] [data-step-status-edge][data-signal="failed"]');
        if (!edge) return null;
        const r = edge.getBoundingClientRect();
        return { w: +r.width.toFixed(1), h: +r.height.toFixed(1), bg: getComputedStyle(edge).backgroundColor };
      })();
      return {
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        blocks,
        imgFrames,
        stepGroupGeom,
        syntheticSignals,
        stepGroups,
        statusEdge,
      };
    });

    let copyHoverVisuals = null;
    let copyHoverBg = null;
    let rowHoverVisuals = null;
    if (view.name === "desktop" && style === "flat") {
      const copyBtn = page.locator("[data-code-copy]").first();
      await copyBtn.hover();
      await page.waitForTimeout(60);
      copyHoverBg = await copyBtn.evaluate((el) => getComputedStyle(el).backgroundColor);
      copyHoverVisuals = await inspectVisualInvariants(page);

      const lastStepSummary = page.locator('[data-audit-case="expanded-steps"] [data-step-row] > summary').last();
      if ((await lastStepSummary.count()) > 0) {
        await lastStepSummary.hover();
        await page.waitForTimeout(60);
        rowHoverVisuals = await inspectVisualInvariants(page);
      }
      await snap(page.locator("[data-fixture-root]"), { path: `${out}/transcript-cards-${theme}-${view.name}.png`, animations: "disabled" });
    } else if (style === "flat") {
      await snap(page.locator("[data-fixture-root]"), { path: `${out}/transcript-cards-${theme}-${view.name}.png`, animations: "disabled" });
    }

    results.push({ mode: `transcript-cards-${style}`, theme, viewport: view.name, ...measured });
    if (measured.overflow.doc > measured.overflow.win + 1) fail("transcript-cards.overflow", { ...where, ...measured.overflow }, "no horizontal overflow");
    if (resting.invalidRadiusShadow.length) fail("transcript-cards.radius-shadow", { ...where, items: resting.invalidRadiusShadow.slice(0, 5) }, "V1/V2 at rest");
    if (resting.invalidBorderW.length) fail("transcript-cards.border-width", { ...where, items: resting.invalidBorderW.slice(0, 5) }, "V3 at rest");
    if (resting.invalidColor.length) fail("transcript-cards.color", { ...where, items: resting.invalidColor.slice(0, 5) }, "V4/V5 at rest");
    if (measured.blocks.length < 3) fail("transcript-cards.code-blocks", { ...where, count: measured.blocks.length }, "3 fenced code blocks (including language-less)");
    for (const block of measured.blocks) {
      if (!block.label) fail("transcript-cards.code-label", { ...where, block }, "non-empty language or fallback label");
      if (block.copyBg !== "rgba(0, 0, 0, 0)" && block.copyBg !== "transparent") fail("transcript-cards.copy-rest-bg", { ...where, block }, "transparent copy button at rest");
      if (block.copyRadius !== "2px") fail("transcript-cards.copy-radius", { ...where, block }, "2px concentric copy button radius");
      if (block.blockOverflow > 1 || block.preOverflow > 1) fail("transcript-cards.code-wrap", { ...where, block }, "long unbreakable strings wrap without overflowing code block");
    }
    for (const frame of measured.imgFrames) {
      if (frame.dw > 1.5 || frame.dh > 1.5) fail("transcript-cards.image-hug", { ...where, frame }, "user message image frame hugs image within 1.5px");
    }
    if (measured.stepGroupGeom.length === 0) fail("transcript-cards.step-group-geom", { ...where, count: 0 }, "expanded step group rows measured");
    for (const geom of measured.stepGroupGeom) {
      if (geom.guideDelta > 2) fail("transcript-cards.guide-under-caret", { ...where, geom }, "step-group vertical guide centered under group chevron (<= 2px)");
      if (geom.alignDelta > 2) fail("transcript-cards.row-caret-align", { ...where, geom }, "step row chevron left-aligned with group label (<= 2px)");
      if (geom.indent < 15 || geom.indent > 22) fail("transcript-cards.group-indent", { ...where, geom }, "step-group total indent within 16-20px (tolerance 15-22px)");
    }
    const badGroups = measured.stepGroups.filter(
      (g) => g.maxBorderW > 0 || g.bg === "rgba(0, 0, 0, 0)" || g.bg === "transparent" || g.overflowX !== "visible" || g.overflowY !== "visible",
    );
    if (measured.stepGroups.length === 0 || badGroups.length > 0) {
      fail("transcript-cards.group-flat", { ...where, badGroups, count: measured.stepGroups.length }, "StepGroups have 0px border, tonal bg-raised fill, and unclipped overflow");
    }
    if (!measured.statusEdge || measured.statusEdge.w < 1.5 || measured.statusEdge.h < 12) {
      fail("transcript-cards.status-edge", { ...where, statusEdge: measured.statusEdge }, "failed StepGroup displays visible 2px status edge");
    }
    if (!collapsedLiveDot || collapsedLiveDot.w < 4 || collapsedLiveDot.h < 4) {
      fail("transcript-cards.running-live-dot", { ...where, collapsedLiveDot }, "collapsed running StepGroup displays visible green LiveDot");
    }
    if (!/1 running/i.test(runningStepsCheck.runningBadgeText)) {
      fail("transcript-cards.running-count", { ...where, text: runningStepsCheck.runningBadgeText }, "collapsed running StepGroup displays '1 running' count");
    }
    if (
      !runningStepsCheck.thinkingDot ||
      runningStepsCheck.thinkingDot.w < 4 ||
      runningStepsCheck.thinkingDot.h < 4 ||
      !runningStepsCheck.thinkingBg ||
      runningStepsCheck.thinkingBg === "rgba(0, 0, 0, 0)" ||
      runningStepsCheck.thinkingBg === "transparent" ||
      !runningStepsCheck.thinkingSr
    ) {
      fail("transcript-cards.running-thinking", { ...where, runningStepsCheck }, "trailing running thinking row displays visible LiveDot, raised surface, and sr-only status");
    }
    if (!runningStepsCheck.liveToolDuration) {
      fail("transcript-cards.running-tool-duration", { ...where, liveToolDuration: runningStepsCheck.liveToolDuration }, "trailing running tool row displays live elapsed duration");
    }
    if (
      !focusRing ||
      !focusRing.focusVisible ||
      focusRing.outlineWidth !== "2px" ||
      focusRing.outlineStyle !== "solid" ||
      focusRing.detailsOverflow !== "visible/visible"
    ) {
      fail("transcript-cards.focus-ring", { ...where, focusRing }, "StepGroup summary shows unclipped 2px solid :focus-visible outline");
    }
    // Expand a step row inside expanded-steps to assert flat borderless detail (root + all descendants) with no leftward overhang.
    const stepSummary = page.locator('[data-audit-case="expanded-steps"] [data-step-row="tool"] > summary').first();
    if ((await stepSummary.count()) > 0) {
      await stepSummary.click();
      await page.mouse.move(0, 0);
      await page.waitForTimeout(80);
      const detailCheck = await page.evaluate(() => {
        const detail = document.querySelector('[data-audit-case="expanded-steps"] [data-step-detail]');
        if (!detail) return null;
        const borderViolations = [];
        for (const el of [detail, ...detail.querySelectorAll("*")]) {
          if (el.tagName === "IMG") continue;
          const est = getComputedStyle(el);
          const t = parseFloat(est.borderTopWidth) || 0;
          const r = parseFloat(est.borderRightWidth) || 0;
          const b = parseFloat(est.borderBottomWidth) || 0;
          const l = parseFloat(est.borderLeftWidth) || 0;
          if (el.hasAttribute("data-diff-gutter")) {
            if (t > 0 || b > 0 || l > 0 || r > 1.05) {
              borderViolations.push({ tag: el.tagName.toLowerCase(), attr: "data-diff-gutter", t, r, b, l });
            }
            continue;
          }
          if (t > 0 || r > 0 || b > 0 || l > 0) {
            borderViolations.push({ tag: el.tagName.toLowerCase(), t, r, b, l, text: (el.textContent ?? "").trim().slice(0, 32) });
          }
        }
        const dr = detail.getBoundingClientRect();
        const caret = detail.closest("[data-step-row]")?.querySelector(":scope > summary [data-row-caret]");
        const caretLeft = caret ? caret.getBoundingClientRect().left : dr.left;
        return { borderViolations, overhangLeft: +(caretLeft - dr.left).toFixed(1) };
      });
      const detailVisuals = await inspectVisualInvariants(page);
      if (!detailCheck || detailCheck.borderViolations.length > 0 || detailCheck.overhangLeft > 1) {
        fail("transcript-cards.detail-flat", { ...where, detailCheck }, "expanded step detail and descendants have 0px border (except diff gutter hairline and images) and do not jut left past step caret");
      }
      if (detailVisuals.invalidRadiusShadow.length) {
        fail("transcript-cards.detail-v1v2", { ...where, items: detailVisuals.invalidRadiusShadow.slice(0, 5) }, "V1/V2 pass with expanded step detail");
      }
    }
    // Expand the subagent card and an inner step: verify card has 0px border, inner code well and running row contrast with the raised card surface, and inner detail stays borderless.
    const subagentBtn = page.locator('[data-audit-case="subagent-steps"] [data-subagent-card] > button').first();
    if ((await subagentBtn.count()) > 0) {
      await subagentBtn.click();
      await page.waitForSelector('[data-audit-case="subagent-steps"] [data-step-row="tool"]', { timeout: 5_000 });
      const innerSummary = page.locator('[data-audit-case="subagent-steps"] details[data-step-row="tool"] > summary').first();
      await innerSummary.click();
      await page.mouse.move(0, 0);
      await page.waitForTimeout(80);
      const subTall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
      if (subTall + 24 > view.height) await page.setViewportSize({ width: view.width, height: subTall + 24 });
      await page.waitForTimeout(60);
      const subagentCheck = await page.evaluate(() => {
        const card = document.querySelector('[data-audit-case="subagent-steps"] [data-subagent-card]');
        if (!card) return null;
        const cst = getComputedStyle(card);
        const cardMaxBorderW = Math.max(
          parseFloat(cst.borderTopWidth) || 0,
          parseFloat(cst.borderRightWidth) || 0,
          parseFloat(cst.borderBottomWidth) || 0,
          parseFloat(cst.borderLeftWidth) || 0,
        );
        const cardBg = cst.backgroundColor;
        const wells = [...card.querySelectorAll("[data-step-well]")].map((well) => ({
          bg: getComputedStyle(well).backgroundColor,
        }));
        const runningEl = [...card.querySelectorAll('[data-step-row="tool"] > summary, [data-step-row="tool"] > div')].find((el) => el.querySelector("[data-live]"));
        const runningBg = runningEl ? getComputedStyle(runningEl).backgroundColor : null;
        const detailBorderViolations = [];
        for (const detail of card.querySelectorAll("[data-step-detail]")) {
          for (const el of [detail, ...detail.querySelectorAll("*")]) {
            if (el.tagName === "IMG") continue;
            const est = getComputedStyle(el);
            const t = parseFloat(est.borderTopWidth) || 0;
            const r = parseFloat(est.borderRightWidth) || 0;
            const b = parseFloat(est.borderBottomWidth) || 0;
            const l = parseFloat(est.borderLeftWidth) || 0;
            if (el.hasAttribute("data-diff-gutter")) {
              if (t > 0 || b > 0 || l > 0 || r > 1.05) {
                detailBorderViolations.push({ tag: el.tagName.toLowerCase(), attr: "data-diff-gutter", t, r, b, l });
              }
              continue;
            }
            if (t > 0 || r > 0 || b > 0 || l > 0) {
              detailBorderViolations.push({ tag: el.tagName.toLowerCase(), t, r, b, l, text: (el.textContent ?? "").trim().slice(0, 32) });
            }
          }
        }
        return { cardMaxBorderW, cardBg, wells, runningBg, detailBorderViolations };
      });
      const subagentVisuals = await inspectVisualInvariants(page);
      const isTransparent = (bg) => !bg || bg === "rgba(0, 0, 0, 0)" || bg === "transparent";
      if (
        !subagentCheck ||
        subagentCheck.cardMaxBorderW > 0 ||
        isTransparent(subagentCheck.cardBg) ||
        subagentCheck.wells.length === 0 ||
        subagentCheck.wells.some((w) => isTransparent(w.bg) || w.bg === subagentCheck.cardBg) ||
        isTransparent(subagentCheck.runningBg) ||
        subagentCheck.runningBg === subagentCheck.cardBg ||
        subagentCheck.detailBorderViolations.length > 0
      ) {
        fail(
          "transcript-cards.subagent-surface",
          { ...where, subagentCheck },
          "subagent card has 0px border, inner code wells and running row have distinct bg from raised card, and inner step details have 0px borders",
        );
      }
      if (subagentVisuals.invalidRadiusShadow.length) {
        fail("transcript-cards.subagent-v1v2", { ...where, items: subagentVisuals.invalidRadiusShadow.slice(0, 5) }, "V1/V2 pass with expanded subagent card and inner step detail");
      }
    }
    if (measured.syntheticSignals !== 1) fail("transcript-cards.synthetic-signal-once", { ...where, count: measured.syntheticSignals }, "synthetic notice exposes exactly one data-signal=warn node");
    if (copyHoverVisuals) {
      if (!copyHoverBg || copyHoverBg === "rgba(0, 0, 0, 0)" || copyHoverBg === "transparent") fail("transcript-cards.copy-hover-bg", copyHoverBg, "non-transparent hover tint on copy button");
      if (copyHoverVisuals.invalidRadiusShadow.length) fail("transcript-cards.copy-hover-concentric", copyHoverVisuals.invalidRadiusShadow.slice(0, 5), "V1/V2 concentric copy button on hover");
    }
    if (rowHoverVisuals && rowHoverVisuals.invalidRadiusShadow.length) {
      fail("transcript-cards.step-hover-concentric", rowHoverVisuals.invalidRadiusShadow.slice(0, 5), "V1/V2 concentric last step row on hover");
    }
  }
  await page.close();
}

/**
 * Session decision cards, header metadata chips, activity bar, jump-to-latest
 * button, background task panel, and split-pane picker (`?fixture=session-mobile`):
 * verifies V1–V5 (concentricity, shadows, borders, signal-gated colors), strict
 * zero horizontal/vertical overflow across en / zh-CN / ja (especially 390px
 * permission & question badges), and 36px touch targets on clickable header chips.
 */
async function auditSessionMobile(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "session-mobile", id, actual, expected });

  // 1. Permission & Question cards across en, zh-CN, ja (strict overflow, V1–V5, radii, touch targets).
  for (const lang of ["en", "zh-CN", "ja"]) {
    const where = { lang };
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=session-mobile&part=cards&theme=${theme}&lang=${lang}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector('[data-permission="pending"]', { timeout: 5_000 });
    await page.waitForSelector('[data-question="pending"]', { timeout: 5_000 });
    await page.waitForTimeout(80);

    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 24) });
    await page.waitForTimeout(60);

    const visuals = await inspectVisualInvariants(page);
    const cardMetrics = await page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]");
      const directSections = root ? root.querySelectorAll(":scope > [data-audit-case] > [data-audit-case]").length : 0;
      const permCards = [...document.querySelectorAll("[data-permission]")];
      const questionCards = [...document.querySelectorAll("[data-question]")];
      const warnBadges = [...document.querySelectorAll('[data-permission="pending"] [data-signal="warn"], [data-question="pending"] [data-signal="warn"]')]
        .filter((el) => el.tagName === "SPAN")
        .map((el) => {
          const r = el.getBoundingClientRect();
          const st = getComputedStyle(el);
          return {
            text: (el.textContent ?? "").trim(),
            w: +r.width.toFixed(1),
            h: +r.height.toFixed(1),
            radius: st.borderTopLeftRadius,
            scrollW: el.scrollWidth,
            clientW: el.clientWidth,
            scrollH: el.scrollHeight,
            clientH: el.clientHeight,
            overflowX: el.scrollWidth > el.clientWidth,
            overflowY: el.scrollHeight > el.clientHeight,
          };
        });
      const actionBtns = [...document.querySelectorAll('[data-permission="pending"] fieldset button, [data-question="pending"] fieldset button')]
        .map((btn) => {
          const r = btn.getBoundingClientRect();
          const st = getComputedStyle(btn);
          return {
            text: (btn.textContent ?? "").trim() || btn.getAttribute("aria-label") || "",
            h: +r.height.toFixed(1),
            radius: st.borderTopLeftRadius,
          };
        });
      const checkboxes = [...document.querySelectorAll('[data-question="pending"] [role="checkbox"] > span[aria-hidden="true"]')]
        .map((el) => getComputedStyle(el).borderTopLeftRadius);
      return {
        directSections,
        permRadii: permCards.map((el) => getComputedStyle(el).borderTopLeftRadius),
        questionRadii: questionCards.map((el) => getComputedStyle(el).borderTopLeftRadius),
        warnBadges,
        actionBtns,
        checkboxes,
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
      };
    });

    results.push({ mode: `session-mobile-cards-${lang}`, theme, viewport: view.name, ...cardMetrics });
    if (cardMetrics.directSections === 0) fail("session-mobile.cards.sections", { ...where, count: 0 }, "> 0 card fixture sections matched by :scope >");
    if (cardMetrics.overflow.doc > cardMetrics.overflow.win) fail("session-mobile.cards.overflow", { ...where, ...cardMetrics.overflow }, "strict scrollWidth <= innerWidth");
    if (visuals.invalidRadiusShadow.length) fail("session-mobile.cards.radius-shadow", { ...where, items: visuals.invalidRadiusShadow.slice(0, 5) }, "V1/V2");
    if (visuals.invalidBorderW.length) fail("session-mobile.cards.border-width", { ...where, items: visuals.invalidBorderW.slice(0, 5) }, "V3");
    if (visuals.invalidColor.length) fail("session-mobile.cards.color", { ...where, items: visuals.invalidColor.slice(0, 5) }, "V4/V5");
    if (cardMetrics.permRadii.length < 2 || cardMetrics.permRadii.some((r) => r !== "6px")) {
      fail("session-mobile.permission.radius", { ...where, radii: cardMetrics.permRadii }, "permission cards use 6px rounded-md");
    }
    if (cardMetrics.questionRadii.length < 3 || cardMetrics.questionRadii.some((r) => r !== "6px")) {
      fail("session-mobile.question.radius", { ...where, radii: cardMetrics.questionRadii }, "question cards use 6px rounded-md");
    }
    if (cardMetrics.warnBadges.length < 3) fail("session-mobile.badges.count", { ...where, count: cardMetrics.warnBadges.length }, ">= 3 pending warn badges");
    for (const badge of cardMetrics.warnBadges) {
      if (badge.overflowX || badge.overflowY || badge.radius !== "4px") {
        fail("session-mobile.badges.no-overflow", { ...where, badge }, "warn badge has 4px radius and strict zero X/Y overflow");
      }
    }
    if (cardMetrics.actionBtns.length < 5) fail("session-mobile.actions.count", { ...where, count: cardMetrics.actionBtns.length }, ">= 5 decision action buttons");
    for (const btn of cardMetrics.actionBtns) {
      if (btn.radius !== "4px") fail("session-mobile.actions.radius", { ...where, btn }, "decision action buttons use 4px rounded-sm");
      if (view.name === "mobile" && btn.h < 35.5) fail("session-mobile.actions.touch-height", { ...where, btn }, "touch decision action buttons >= 36px");
    }
    if (cardMetrics.checkboxes.length === 0 || cardMetrics.checkboxes.some((r) => r !== "3px")) {
      fail("session-mobile.question.checkbox-radius", { ...where, checkboxes: cardMetrics.checkboxes }, "question checkboxes use 3px rounded-xs");
    }
    if (lang === "en") {
      await snap(page.locator("[data-fixture-root]"), { path: `${out}/session-mobile-cards-${theme}-${view.name}.png`, animations: "disabled" });
    }
  }

  // 2. Real SessionDetail: header metadata chips (AgentName, AccountBadge, ModelDrift, SessionMeta),
  //    ActivityBar Stop button, and Jump-to-latest button.
  await page.setViewportSize({ width: view.width, height: view.height });
  await page.goto(`${base}ui-audit/index.html?fixture=session-mobile&part=session&theme=${theme}&lang=en`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("button[data-agent-name]", { timeout: 5_000 });
  await page.waitForSelector('button[aria-label="session details"]', { timeout: 5_000 });
  await page.waitForSelector("[data-activity-bar] button", { timeout: 5_000 });
  await page.waitForSelector('header button[data-signal="warn"]', { timeout: 5_000 });
  await page.waitForTimeout(120);
  await page.evaluate(() => {
    const scroller = document.querySelector(".transcript-scroll");
    if (scroller) {
      scroller.scrollTop = 0;
      scroller.dispatchEvent(new Event("scroll", { bubbles: true }));
    }
  });
  await page.waitForSelector('button[aria-label="jump to the newest messages"]:not([inert])', { timeout: 5_000 });
  await page.waitForTimeout(80);

  const sessionVisuals = await inspectVisualInvariants(page);
  const sessionMetrics = await page.evaluate(() => {
    const header = document.querySelector("header");
    const headerRows = header ? header.querySelectorAll(":scope > div").length : 0;
    const measureBtn = (el) => {
      if (!el) return null;
      const r = el.getBoundingClientRect();
      const st = getComputedStyle(el);
      return { w: +r.width.toFixed(1), h: +r.height.toFixed(1), radius: st.borderTopLeftRadius };
    };
    const agent = document.querySelector("header button[data-agent-name]");
    const meta = document.querySelector('header button[aria-label="session details"]');
    const drift = document.querySelector('header button[data-signal="warn"]');
    const account = [...document.querySelectorAll("header button")].find((b) => b.getAttribute("title") === "switch account") ?? null;
    const jump = document.querySelector('button[aria-label="jump to the newest messages"]');
    const stop = document.querySelector("[data-activity-bar] button");
    return {
      headerRows,
      agent: measureBtn(agent),
      meta: measureBtn(meta),
      drift: measureBtn(drift),
      account: measureBtn(account),
      jump: measureBtn(jump),
      stop: measureBtn(stop),
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
  results.push({ mode: "session-mobile-session", theme, viewport: view.name, ...sessionMetrics });
  if (sessionMetrics.headerRows < 2) fail("session-mobile.header.rows", { count: sessionMetrics.headerRows }, "SessionHeader renders 2 rows via :scope > div");
  if (sessionMetrics.overflow.doc > sessionMetrics.overflow.win) fail("session-mobile.session.overflow", sessionMetrics.overflow, "strict scrollWidth <= innerWidth");
  if (sessionVisuals.invalidRadiusShadow.length) fail("session-mobile.session.radius-shadow", sessionVisuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
  if (sessionVisuals.invalidBorderW.length) fail("session-mobile.session.border-width", sessionVisuals.invalidBorderW.slice(0, 5), "V3");
  if (sessionVisuals.invalidColor.length) fail("session-mobile.session.color", sessionVisuals.invalidColor.slice(0, 5), "V4/V5");
  for (const [label, chip] of [
    ["agent", sessionMetrics.agent],
    ["meta", sessionMetrics.meta],
    ["drift", sessionMetrics.drift],
    ["account", sessionMetrics.account],
    ["jump", sessionMetrics.jump],
    ["stop", sessionMetrics.stop],
  ]) {
    if (!chip) {
      fail(`session-mobile.session.${label}.present`, null, `${label} button present`);
      continue;
    }
    const expectedRadius = label === "jump" ? "6px" : "4px";
    if (chip.radius !== expectedRadius) {
      fail(`session-mobile.session.${label}.radius`, chip, `${label} uses ${expectedRadius} ${label === "jump" ? "rounded-md" : "rounded-sm"}`);
    }
    if (label === "jump") {
      const expectedSize = view.name === "mobile" ? 36 : 28;
      if (Math.abs(chip.h - expectedSize) > 1 || Math.abs(chip.w - expectedSize) > 1) {
        fail("session-mobile.session.jump.size", chip, `jump button measures ${expectedSize}×${expectedSize}px on ${view.name}`);
      }
    }
    if (view.name === "mobile" && ["agent", "meta", "drift", "account"].includes(label) && Math.abs(chip.h - 36) > 1) {
      fail(`session-mobile.session.${label}.touch-height`, chip, `${label} measures 36px on touch`);
    }
  }
  if (view.name === "desktop") {
    for (const w of [1280, 1225]) {
      await page.setViewportSize({ width: w, height: 800 });
      await page.waitForTimeout(40);
      const ov = await page.evaluate(() => ({ doc: document.documentElement.scrollWidth, win: window.innerWidth }));
      if (ov.doc > ov.win) fail(`session-mobile.session.overflow-${w}`, ov, `strict scrollWidth <= ${w}`);
    }
    await page.setViewportSize({ width: view.width, height: view.height });
  }

  // 3. BackgroundTaskPanel & SecondaryPane (PanePicker + SessionPickerPanel PickerShell).
  await page.goto(`${base}ui-audit/index.html?fixture=session-mobile&part=bg-pane&theme=${theme}&lang=en`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-background-panel]", { timeout: 5_000 });
  await page.waitForSelector('[data-audit-case="secondary-pane"]', { timeout: 5_000 });
  await page.waitForTimeout(80);
  const bgPaneTall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
  await page.setViewportSize({ width: view.width, height: Math.max(view.height, bgPaneTall + 24) });
  await page.waitForTimeout(60);

  const bgPaneVisuals = await inspectVisualInvariants(page);
  const bgPaneMetrics = await page.evaluate(() => {
    const bgFrames = [...document.querySelectorAll("[data-background-panel] > div")].map((el) => {
      const st = getComputedStyle(el);
      const row = el.querySelector("summary, button");
      return {
        radius: st.borderTopLeftRadius,
        rowRadius: row ? getComputedStyle(row).borderTopLeftRadius : null,
      };
    });
    const pickerCards = [...document.querySelectorAll('[data-audit-case="secondary-pane"] button')]
      .filter((b) => !b.getAttribute("aria-label"))
      .map((b) => getComputedStyle(b).borderTopLeftRadius);
    return {
      bgFrames,
      pickerCards,
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
  if (bgPaneMetrics.overflow.doc > bgPaneMetrics.overflow.win) fail("session-mobile.bg-pane.overflow", bgPaneMetrics.overflow, "strict scrollWidth <= innerWidth");
  if (bgPaneVisuals.invalidRadiusShadow.length) fail("session-mobile.bg-pane.radius-shadow", bgPaneVisuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
  if (bgPaneVisuals.invalidBorderW.length) fail("session-mobile.bg-pane.border-width", bgPaneVisuals.invalidBorderW.slice(0, 5), "V3");
  if (bgPaneVisuals.invalidColor.length) fail("session-mobile.bg-pane.color", bgPaneVisuals.invalidColor.slice(0, 5), "V4/V5");
  if (bgPaneMetrics.bgFrames.length < 2 || bgPaneMetrics.bgFrames.some((f) => f.radius !== "6px" || f.rowRadius !== "4px")) {
    fail("session-mobile.background.frame", bgPaneMetrics.bgFrames, "background panel frames use 6px rounded-md with concentric 4px rounded-sm rows");
  }
  if (bgPaneMetrics.pickerCards.length < 4 || bgPaneMetrics.pickerCards.some((r) => r !== "6px")) {
    fail("session-mobile.pane-picker.cards", bgPaneMetrics.pickerCards, ">= 4 pane picker cards use 6px rounded-md");
  }

  // Click "Session" to open SessionPickerPanel (PickerShell) and verify V1–V5 + 6px shell + overflow.
  await page.locator('[data-audit-case="secondary-pane"] button', { hasText: "Session" }).click();
  await page.waitForSelector('[data-audit-case="secondary-pane"] input', { timeout: 5_000 });
  await page.waitForTimeout(80);
  const shellVisuals = await inspectVisualInvariants(page);
  const shellMetrics = await page.evaluate(() => {
    const pane = document.querySelector('[data-audit-case="secondary-pane"]');
    const headers = pane ? [...pane.querySelectorAll("header")] : [];
    const shell = headers[1]?.parentElement ?? null;
    const st = shell ? getComputedStyle(shell) : null;
    return {
      headerCount: headers.length,
      shellRadius: st?.borderTopLeftRadius ?? null,
      shellOverflow: st?.overflow ?? null,
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
  results.push({ mode: "session-mobile-bg-pane", theme, viewport: view.name, ...bgPaneMetrics, shellMetrics });
  if (shellMetrics.overflow.doc > shellMetrics.overflow.win) fail("session-mobile.picker-shell.overflow", shellMetrics.overflow, "strict scrollWidth <= innerWidth");
  if (shellMetrics.headerCount < 2 || shellMetrics.shellRadius !== "6px" || shellMetrics.shellOverflow !== "hidden") {
    fail("session-mobile.picker-shell.frame", shellMetrics, "PickerShell uses 6px rounded-md + overflow-hidden");
  }
  if (shellVisuals.invalidRadiusShadow.length) fail("session-mobile.picker-shell.radius-shadow", shellVisuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
  if (shellVisuals.invalidBorderW.length) fail("session-mobile.picker-shell.border-width", shellVisuals.invalidBorderW.slice(0, 5), "V3");
  if (shellVisuals.invalidColor.length) fail("session-mobile.picker-shell.color", shellVisuals.invalidColor.slice(0, 5), "V4/V5");

  await page.close();
}

/**
 * Permission picker dual-state and pending bar (`?fixture=permission-pending`):
 * verifies closed pending dot, open dropdown "In effect"/"Pending" hints,
 * every engine pending bar state, Apply-now interactive states (confirm,
 * applying, applied, failed, timeout) and save-failure rollback, enforcing
 * visible text, strict scrollWidth <= clientWidth, mobile >= 36px touch
 * targets, and V1–V5 visual invariants.
 */
async function auditPermissionPending(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "permission-pending", id, actual, expected });
  const isMobile = view.name === "mobile";
  const foot = { x: 0, y: view.height - 420, width: view.width, height: 420 };

  const load = async (scenario) => {
    await page.goto(`${base}ui-audit/index.html?fixture=permission-pending&scenario=${scenario}&theme=${theme}&lang=en`);
    await page.evaluate(() => document.fonts.ready);
    if (isMobile) {
      await page.waitForSelector("[data-composer] textarea", { timeout: 10_000 });
      const collapsedTa = page.locator("[data-composer-collapsed] textarea");
      if ((await collapsedTa.count()) > 0) {
        await collapsedTa.click();
        await page.waitForTimeout(80);
      }
    }
    await page.locator('[role="combobox"][aria-label^="permission"]').first().waitFor({ timeout: 10_000 });
    await page.waitForTimeout(150);
  };

  const checkBarAndVisuals = async (tag, opts = {}) => {
    if (isMobile) await page.waitForTimeout(200);
    const visuals = await inspectVisualInvariants(page);
    const metrics = await page.evaluate(() => {
      const bar = document.querySelector("[data-permission-pending-bar]");
      const btn = document.querySelector("[data-permission-apply-button]");
      const saveErr = document.querySelector("[data-permission-save-error]");
      const dot = document.querySelector("[data-permission-pending-dot]");
      const trigger = document.querySelector('[role="combobox"][aria-label^="permission"]');
      const barRect = bar?.getBoundingClientRect() ?? null;
      const btnRect = btn?.getBoundingClientRect() ?? null;
      return {
        hasBar: bar !== null,
        barText: bar?.textContent?.trim() ?? "",
        barState: bar?.getAttribute("data-apply-state") ?? null,
        barOverflow: bar ? bar.scrollWidth > bar.clientWidth : false,
        barHeight: barRect?.height ?? 0,
        hasBtn: btn !== null,
        btnDisabled: btn ? btn.hasAttribute("disabled") : null,
        btnHeight: btnRect?.height ?? 0,
        btnOverflow: btn ? btn.scrollWidth > btn.clientWidth : false,
        hasDot: dot !== null,
        triggerText: trigger?.textContent?.trim() ?? "",
        triggerSignal: trigger?.getAttribute("data-signal") ?? null,
        hasSaveErr: saveErr !== null,
        saveErrText: saveErr?.textContent?.trim() ?? "",
        docOverflow: document.documentElement.scrollWidth > window.innerWidth,
      };
    });
    results.push({ mode: `permission-pending-${tag}`, theme, viewport: view.name, ...metrics });
    if (metrics.docOverflow) fail(`permission-pending.${tag}.doc-overflow`, metrics, "scrollWidth <= innerWidth");
    if (metrics.barOverflow) fail(`permission-pending.${tag}.bar-overflow`, metrics, "bar scrollWidth <= clientWidth");
    if (metrics.btnOverflow) fail(`permission-pending.${tag}.btn-overflow`, metrics, "button scrollWidth <= clientWidth");
    if (opts.expectBar !== false && (!metrics.hasBar || !metrics.barText || metrics.barHeight <= 0)) {
      fail(`permission-pending.${tag}.bar-visible`, metrics, "visible non-empty pending bar text");
    }
    if (opts.expectBtn === true && !metrics.hasBtn) {
      fail(`permission-pending.${tag}.btn-present`, metrics, "Apply now button present");
    }
    if (opts.expectBtn === false && metrics.hasBtn) {
      fail(`permission-pending.${tag}.btn-absent`, metrics, "no Apply now button");
    }
    if (opts.expectBtnDisabled !== undefined && metrics.btnDisabled !== opts.expectBtnDisabled) {
      fail(`permission-pending.${tag}.btn-disabled`, metrics.btnDisabled, String(opts.expectBtnDisabled));
    }
    if (isMobile && metrics.hasBtn && metrics.btnHeight < 36) {
      fail(`permission-pending.${tag}.touch-target`, metrics.btnHeight, ">= 36px on mobile");
    }
    if (visuals.invalidRadiusShadow.length) fail(`permission-pending.${tag}.radius-shadow`, visuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
    if (visuals.invalidBorderW.length) fail(`permission-pending.${tag}.border-width`, visuals.invalidBorderW.slice(0, 5), "V3");
    if (visuals.invalidColor.length) fail(`permission-pending.${tag}.color`, visuals.invalidColor.slice(0, 5), "V4/V5");
    return metrics;
  };

  // 1. Claude idle: picker closed (pending dot) + open (In effect / Pending hints) + pending bar.
  await load("claude-idle");
  const idleMetrics = await checkBarAndVisuals("claude-idle", { expectBtn: true, expectBtnDisabled: false });
  if (!idleMetrics.hasDot) fail("permission-pending.claude-idle.dot", idleMetrics, "pending dot visible on closed trigger");
  await snap(page, { path: `${out}/permission-pending-claude-idle-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  await page.locator('[role="combobox"][aria-label^="permission"]').first().click();
  await page.waitForSelector('[role="listbox"] [role="option"]', { timeout: 5_000 });
  await page.waitForTimeout(150);
  const openHints = await page.evaluate(() => {
    const list = [...document.querySelectorAll('[role="listbox"]')].at(-1);
    const options = [...(list?.querySelectorAll('[role="option"]') ?? [])];
    return options.map((o) => ({
      text: o.textContent ?? "",
      hint: o.querySelector("[data-option-hint]")?.textContent ?? null,
    }));
  });
  const openVisuals = await inspectVisualInvariants(page);
  if (openHints.length === 0) fail("permission-pending.open.options", openHints, "option rows present");
  if (!openHints.some((o) => o.text.startsWith("acceptEdits") && (o.hint === "In effect" || o.hint?.startsWith("In effect · ")))) {
    fail("permission-pending.open.in-effect-hint", openHints, 'acceptEdits marked "In effect"');
  }
  if (!openHints.some((o) => o.text.startsWith("plan") && (o.hint === "Pending" || o.hint?.startsWith("Pending · ")))) {
    fail("permission-pending.open.pending-hint", openHints, 'plan marked "Pending"');
  }
  if (openVisuals.invalidRadiusShadow.length) fail("permission-pending.open.radius-shadow", openVisuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
  if (openVisuals.invalidColor.length) fail("permission-pending.open.color", openVisuals.invalidColor.slice(0, 5), "V4/V5");
  await snap(page, { path: `${out}/permission-pending-picker-open-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
  await page.keyboard.press("Escape");

  // 2. Claude with 2 background + 1 scheduled tasks + confirm dialog.
  await load("claude-tasks");
  const tasksMetrics = await checkBarAndVisuals("claude-tasks", { expectBtn: true, expectBtnDisabled: false });
  if (!tasksMetrics.barText.includes("2 background tasks") || !tasksMetrics.barText.includes("1 scheduled task")) {
    fail("permission-pending.claude-tasks.counts", tasksMetrics.barText, "mentions 2 background tasks and 1 scheduled task");
  }
  await snap(page, { path: `${out}/permission-pending-claude-tasks-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
  await page.locator("[data-permission-apply-button]").click();
  await page.waitForSelector('[role="dialog"]', { timeout: 5_000 });
  const dialogText = (await page.locator('[role="dialog"]').textContent()) ?? "";
  if (!dialogText.includes("2 background tasks") || !dialogText.includes("1 scheduled task")) {
    fail("permission-pending.claude-tasks.dialog", dialogText, "confirm dialog names both counts");
  }
  await snap(page, { path: `${out}/permission-pending-apply-confirm-${theme}-${view.name}.png`, animations: "disabled" });

  // 3. Claude parked queue head: pending bar stays hidden while picker keeps dot & dropdown labels.
  await load("claude-parked");
  const parkedMetrics = await checkBarAndVisuals("claude-parked", { expectBar: false, expectBtn: false });
  if (parkedMetrics.hasBar) fail("permission-pending.claude-parked.no-dup-bar", parkedMetrics, "no duplicate pending bar when queue head is parked");
  if (!parkedMetrics.hasDot) fail("permission-pending.claude-parked.dot", parkedMetrics, "pending dot stays visible on closed trigger");
  await snap(page, { path: `${out}/permission-pending-claude-parked-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  // 4. Claude busy (button disabled with visible reason).
  await load("claude-busy");
  await checkBarAndVisuals("claude-busy", { expectBtn: true, expectBtnDisabled: true });
  const busyReason = await page.locator("[data-permission-disabled-reason]").textContent();
  if (!busyReason?.trim()) fail("permission-pending.claude-busy.reason", busyReason, "visible disabled reason");
  await snap(page, { path: `${out}/permission-pending-claude-busy-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  // 5. Codex next-turn (no Apply now button).
  await load("codex-next-turn");
  await checkBarAndVisuals("codex-next-turn", { expectBtn: false });
  await snap(page, { path: `${out}/permission-pending-codex-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  // 6. agy Turbo pending on/off (mid-turn and idle) + local idle toggle restarting (LiveDot, no conflicting ActivityBar).
  for (const turboScenario of [
    "agy-turbo-pending-on-busy",
    "agy-turbo-pending-off-busy",
    "agy-turbo-pending-on-idle",
    "agy-turbo-pending-off-idle",
  ]) {
    await load(turboScenario);
    await checkBarAndVisuals(turboScenario, { expectBtn: false });
    await snap(page, { path: `${out}/permission-pending-${turboScenario}-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
  }

  await load("agy-turbo-restarting");
  await page.locator('[role="combobox"][aria-label^="permission"]').first().click();
  await page.waitForSelector('[role="listbox"] [role="option"]', { timeout: 5_000 });
  await page.locator('[role="listbox"] [role="option"]', { hasText: "Turbo" }).click();
  await page.waitForSelector('[data-permission-pending-bar][data-permission-notice-kind="turbo-restarting"]', {
    timeout: 5_000,
  });
  await page.evaluate(() => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  });
  await page.waitForTimeout(300);
  await checkBarAndVisuals("agy-turbo-restarting", { expectBtn: false });
  const hasActivityDuringRestart = (await page.locator("[data-activity-bar]").count()) > 0;
  if (hasActivityDuringRestart) {
    fail("permission-pending.agy-turbo-restarting.no-activity-bar", hasActivityDuringRestart, "no conflicting activity bar while idle-restarting for Turbo");
  }
  await snap(page, { path: `${out}/permission-pending-agy-turbo-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  // 7. Apply-now interactive states (loading, applied, failed, timeout) + save rollback.
  await load("claude-apply-hang");
  await page.locator("[data-permission-apply-button]").click();
  await page.waitForSelector('[data-permission-pending-bar][data-apply-state="applying"]', { timeout: 5_000 });
  await checkBarAndVisuals("apply-loading", { expectBtn: true, expectBtnDisabled: true });
  await snap(page, { path: `${out}/permission-pending-apply-loading-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  await load("claude-apply-ok");
  await page.locator("[data-permission-apply-button]").click();
  await page.waitForSelector('[data-permission-pending-bar][data-apply-state="applied"]', { timeout: 5_000 });
  await checkBarAndVisuals("apply-done", { expectBtn: false });
  await snap(page, { path: `${out}/permission-pending-apply-done-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  await load("claude-apply-fail");
  await page.locator("[data-permission-apply-button]").click();
  await page.waitForSelector('[data-permission-pending-bar][data-apply-state="failed"]', { timeout: 5_000 });
  await page.waitForFunction(
    () => (document.querySelector('[data-permission-pending-bar][data-apply-state="failed"]')?.textContent ?? "").includes("Turn in progress"),
    { timeout: 5_000 },
  );
  const failMetrics = await checkBarAndVisuals("apply-failed", { expectBtn: true });
  await snap(page, { path: `${out}/permission-pending-apply-failed-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  await load("claude-apply-timeout");
  await page.locator("[data-permission-apply-button]").click();
  await page.waitForSelector('[data-permission-pending-bar][data-apply-state="timed-out"]', { timeout: 5_000 });
  await checkBarAndVisuals("apply-timeout", { expectBtn: true, expectBtnDisabled: true });
  await snap(page, { path: `${out}/permission-pending-apply-timeout-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  await load("claude-save-fail");
  await page.locator('[role="combobox"][aria-label^="permission"]').first().click();
  await page.waitForSelector('[role="listbox"] [role="option"]', { timeout: 5_000 });
  await page.locator('[role="listbox"] [role="option"]', { hasText: "plan" }).click();
  await page.waitForSelector("[data-permission-save-error]", { timeout: 5_000 });
  await page.evaluate(() => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  });
  await page.waitForTimeout(300);
  const saveFailMetrics = await checkBarAndVisuals("save-failed", { expectBar: false, expectBtn: false });
  if (saveFailMetrics.hasDot || saveFailMetrics.hasBar || !saveFailMetrics.saveErrText.includes("reverted to acceptEdits")) {
    fail("permission-pending.save-failed.rollback", saveFailMetrics, "rolled back to acceptEdits with no pending dot/bar");
  }
  await snap(page, { path: `${out}/permission-pending-save-failed-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  // 8. Claude unavailable (CLI downgraded requested auto -> default): no pending dot, no Apply now button, "Unavailable" hint in dropdown.
  await load("claude-unavailable");
  const unavailMetrics = await checkBarAndVisuals("claude-unavailable", { expectBar: true, expectBtn: false });
  if (unavailMetrics.hasDot) {
    fail("permission-pending.claude-unavailable.no-dot", unavailMetrics, "no pending dot on closed trigger when mode is unavailable");
  }
  const unavailDom = await page.evaluate(() => {
    const bar = document.querySelector('[data-permission-pending-bar][data-permission-notice-kind="claude-unavailable"]');
    const children = bar ? [...bar.querySelectorAll(":scope > *")] : [];
    const childOverflow = children.some((el) => el.scrollWidth > el.clientWidth);
    return {
      found: bar !== null,
      signal: bar?.getAttribute("data-signal") ?? null,
      childCount: children.length,
      childOverflow,
      text: bar?.textContent?.trim() ?? "",
    };
  });
  if (!unavailDom.found || unavailDom.childCount === 0) {
    fail("permission-pending.claude-unavailable.dom", unavailDom, "unavailable bar present with direct children > 0");
  }
  if (unavailDom.signal !== "warn") {
    fail("permission-pending.claude-unavailable.signal", unavailDom.signal, "warn");
  }
  if (unavailDom.childOverflow) {
    fail("permission-pending.claude-unavailable.child-overflow", unavailDom, "direct children scrollWidth <= clientWidth");
  }
  if (!unavailDom.text.includes("auto") || !unavailDom.text.includes("default")) {
    fail("permission-pending.claude-unavailable.copy", unavailDom.text, "mentions auto and default");
  }
  await snap(page, { path: `${out}/permission-pending-claude-unavailable-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  await page.locator('[role="combobox"][aria-label^="permission"]').first().click();
  await page.waitForSelector('[role="listbox"] [role="option"]', { timeout: 5_000 });
  await page.waitForTimeout(150);
  const unavailOptions = await page.evaluate(() => {
    const list = [...document.querySelectorAll('[role="listbox"]')].at(-1);
    const directOptions = [...(list?.querySelectorAll(':scope > [role="option"]') ?? [])];
    const options = directOptions.length > 0 ? directOptions : [...(list?.querySelectorAll('[role="option"]') ?? [])];
    const listRect = list?.getBoundingClientRect();
    const vw = window.innerWidth;
    return {
      listFound: list !== null,
      listOverflowViewport: listRect ? listRect.left < -1 || listRect.right > vw + 1 : true,
      count: options.length,
      overflow: options.some((o) => o.scrollWidth > o.clientWidth),
      rows: options.map((o) => {
        const rect = o.getBoundingClientRect();
        const style = getComputedStyle(o);
        const hintEl = o.querySelector("[data-option-hint]");
        const hintRect = hintEl?.getBoundingClientRect();
        return {
          text: o.textContent ?? "",
          hint: hintEl?.textContent ?? null,
          visible: rect.width > 0 && rect.height > 0 && style.visibility !== "hidden" && Number(style.opacity) > 0,
          hintVisible: hintEl ? (hintRect ? hintRect.width > 0 && hintRect.height > 0 : false) : null,
          rightOverflow: rect.right > vw + 1,
        };
      }),
    };
  });
  const unavailOpenVisuals = await inspectVisualInvariants(page);
  if (!unavailOptions.listFound || unavailOptions.count === 0) {
    fail("permission-pending.claude-unavailable.options", unavailOptions, "option rows count > 0");
  }
  if (unavailOptions.listOverflowViewport || unavailOptions.overflow || unavailOptions.rows.some((r) => r.rightOverflow)) {
    fail("permission-pending.claude-unavailable.option-overflow", unavailOptions, "options visible within viewport without horizontal overflow");
  }
  if (!unavailOptions.rows.some((o) => o.text.startsWith("auto") && (o.hint === "Unavailable" || o.hint?.startsWith("Unavailable · ")) && o.visible && o.hintVisible)) {
    fail("permission-pending.claude-unavailable.hint", unavailOptions.rows, 'auto marked "Unavailable" and visible');
  }
  if (!unavailOptions.rows.some((o) => o.text.startsWith("default") && (o.hint === "In effect" || o.hint?.startsWith("In effect · ")) && o.visible && o.hintVisible)) {
    fail("permission-pending.claude-unavailable.in-effect-default", unavailOptions.rows, 'default marked "In effect" and visible');
  }
  if (unavailOpenVisuals.invalidRadiusShadow.length) {
    fail("permission-pending.claude-unavailable.open.radius-shadow", unavailOpenVisuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
  }
  if (unavailOpenVisuals.invalidColor.length) {
    fail("permission-pending.claude-unavailable.open.color", unavailOpenVisuals.invalidColor.slice(0, 5), "V4/V5");
  }
  await snap(page, { path: `${out}/permission-pending-claude-unavailable-open-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  // Picking default clears the unavailable bar and leaves no pending dot or overflow.
  await page.locator('[role="listbox"] [role="option"]').filter({ hasText: /^default/ }).first().click();
  await page.evaluate(() => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  });
  await page.waitForTimeout(300);
  const afterPickDefault = await checkBarAndVisuals("claude-unavailable-picked-default", { expectBar: false, expectBtn: false });
  if (afterPickDefault.hasBar || afterPickDefault.hasDot || afterPickDefault.triggerText !== "default" || afterPickDefault.triggerSignal !== null) {
    fail("permission-pending.claude-unavailable.pick-default", afterPickDefault, 'trigger reads "default" with no pending dot, bar, or danger signal');
  }

  // 9. API-stored default: stays default without falling back to acceptEdits or showing pending bar/dot.
  await load("claude-stored-default");
  const storedDefaultMetrics = await checkBarAndVisuals("claude-stored-default", { expectBar: false, expectBtn: false });
  if (storedDefaultMetrics.hasBar || storedDefaultMetrics.hasDot || storedDefaultMetrics.triggerText !== "default" || storedDefaultMetrics.triggerSignal !== null) {
    fail("permission-pending.claude-stored-default.state", storedDefaultMetrics, 'trigger reads "default" with no pending dot, bar, or danger signal');
  }
  await snap(page, { path: `${out}/permission-pending-claude-stored-default-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });

  await page.close();
}

/**
 * Grouped sidebar directory headers (`?fixture=sidebar-groups`): measures real
 * WCAG contrast on label, folder icon, and session count in both light and dark
 * themes, checks visual separation from both ordinary and selected session rows,
 * verifies hover and keyboard `:focus-visible` states, and enforces V1–V5.
 */
async function auditSidebarGroups(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "sidebar-groups", id, actual, expected });
  await page.goto(`${base}ui-audit/index.html?fixture=sidebar-groups&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector('[data-audit-row="sidebar-groups"] button[aria-expanded] [data-label]', { timeout: 5_000 });
  await page.waitForTimeout(120);

  const measureState = () =>
    page.evaluate(() => {
      const canvas = document.createElement("canvas");
      canvas.width = 1;
      canvas.height = 1;
      const ctx2d = canvas.getContext("2d", { willReadFrequently: true });
      const toRgba = (color) => {
        if (!color) return [0, 0, 0, 0];
        ctx2d.clearRect(0, 0, 1, 1);
        ctx2d.fillStyle = color;
        ctx2d.fillRect(0, 0, 1, 1);
        const [r, g, b, a] = ctx2d.getImageData(0, 0, 1, 1).data;
        return [r, g, b, +(a / 255).toFixed(4)];
      };
      const composite = (fg, bg) => {
        const a = fg[3];
        return [
          Math.round(fg[0] * a + bg[0] * (1 - a)),
          Math.round(fg[1] * a + bg[1] * (1 - a)),
          Math.round(fg[2] * a + bg[2] * (1 - a)),
          1,
        ];
      };
      const lin = (v) => {
        const n = v / 255;
        return n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4;
      };
      const lum = ([r, g, b]) => 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
      const cr = (c1, c2) => {
        const [l1, l2] = [lum(c1), lum(c2)].sort((a, b) => b - a);
        return +((l1 + 0.05) / (l2 + 0.05)).toFixed(2);
      };
      const toLab = ([r, g, b]) => {
        const R = lin(r);
        const G = lin(g);
        const B = lin(b);
        const x = (0.4124564 * R + 0.3575761 * G + 0.1804375 * B) / 0.95047;
        const y = 0.2126729 * R + 0.7151522 * G + 0.072175 * B;
        const z = (0.0193339 * R + 0.119192 * G + 0.9503041 * B) / 1.08883;
        const f = (t) => (t > 0.008856 ? Math.cbrt(t) : 7.787 * t + 16 / 116);
        const fx = f(x);
        const fy = f(y);
        const fz = f(z);
        return [116 * fy - 16, 500 * (fx - fy), 200 * (fy - fz)];
      };
      const maxDiff = (a, b) => Math.max(Math.abs(a[0] - b[0]), Math.abs(a[1] - b[1]), Math.abs(a[2] - b[2]));

      const root = document.querySelector("[data-fixture-root]");
      const rootStyle = getComputedStyle(document.documentElement);
      const rootBg = toRgba(root ? getComputedStyle(root).backgroundColor : "#f1f2f4");
      const fgColor = toRgba(getComputedStyle(document.body).color);
      const cardBg = toRgba(rootStyle.getPropertyValue("--color-card").trim());
      const borderStrong = toRgba(rootStyle.getPropertyValue("--color-border-strong").trim());
      const parseInsetStroke = (boxShadow) => {
        if (!boxShadow || boxShadow === "none") return null;
        // Split top-level comma-separated shadow layers.
        const layers = [];
        let depth = 0;
        let start = 0;
        for (let i = 0; i < boxShadow.length; i++) {
          const ch = boxShadow[i];
          if (ch === "(") depth++;
          else if (ch === ")") depth--;
          else if (ch === "," && depth === 0) {
            layers.push(boxShadow.slice(start, i).trim());
            start = i + 1;
          }
        }
        layers.push(boxShadow.slice(start).trim());
        for (const layer of layers) {
          if (!/\binset\b/i.test(layer)) continue;
          const colorMatch = layer.match(/rgba?\([^)]+\)|#[0-9a-f]{3,8}|color\([^)]+\)/i);
          const color = colorMatch ? toRgba(colorMatch[0]) : [0, 0, 0, 0];
          const nums = (layer.replace(colorMatch?.[0] ?? "", " ").match(/-?\d*\.?\d+(?=px|\b)/gi) ?? []).map(Number);
          const [x = 0, y = 0, blur = 0, spread = 0] = nums;
          if (color[3] > 0 && x === 0 && y === 0 && blur === 0 && spread > 0) {
            return { width: spread, color };
          }
        }
        return null;
      };
      const list = document.querySelector('[data-audit-row="sidebar-groups"]');
      const listRectRaw = list?.getBoundingClientRect();
      const scrollerRect = listRectRaw
        ? { top: +listRectRaw.top.toFixed(1), left: +listRectRaw.left.toFixed(1), right: +listRectRaw.right.toFixed(1), bottom: +listRectRaw.bottom.toFixed(1) }
        : null;
      const headers = [...(list?.querySelectorAll("button[aria-expanded]") ?? [])].map((btn) => {
        const bs = getComputedStyle(btn);
        const bg = composite(toRgba(bs.backgroundColor), rootBg);
        const insetStroke = parseInsetStroke(bs.boxShadow);
        const hasBorder = [bs.borderTopWidth, bs.borderRightWidth, bs.borderBottomWidth, bs.borderLeftWidth].some(
          (w) => parseFloat(w) > 0,
        );
        const label = btn.querySelector("[data-label]");
        const ls = label ? getComputedStyle(label) : null;
        const labelRgba = composite(toRgba(ls?.color), bg);
        const svgs = [...btn.querySelectorAll("svg")];
        const folderSvg = svgs[1] ?? svgs[0];
        const folderRgba = composite(toRgba(folderSvg ? getComputedStyle(folderSvg).color : null), bg);
        const countEl = btn.querySelector("span.ml-auto > span:last-child");
        const countRgba = composite(toRgba(countEl ? getComputedStyle(countEl).color : null), bg);
        const br = btn.getBoundingClientRect();
        return {
          name: label?.textContent?.trim() ?? "",
          expanded: btn.getAttribute("aria-expanded"),
          allowColor: btn.hasAttribute("data-allow-color"),
          boxShadow: bs.boxShadow,
          hasBorder,
          hasInsetStroke: insetStroke !== null,
          insetStrokeWidth: insetStroke?.width ?? 0,
          insetStrokeColor: insetStroke?.color ?? null,
          edge: btn.querySelector("[data-edge]")?.getAttribute("data-edge") ?? null,
          working: btn.querySelector('[data-activity="working"]')?.textContent?.trim() ?? null,
          unread: btn.querySelector("[data-unread]")?.getAttribute("data-unread") ?? null,
          h: Math.round(br.height),
          rect: { top: +br.top.toFixed(1), left: +br.left.toFixed(1), right: +br.right.toFixed(1), bottom: +br.bottom.toFixed(1) },
          scrollW: btn.scrollWidth,
          clientW: btn.clientWidth,
          bg,
          bgLab: toLab(bg),
          labelRgba,
          labelWeight: Number(ls?.fontWeight ?? 0),
          labelContrast: cr(labelRgba, bg),
          folderContrast: cr(folderRgba, bg),
          countContrast: cr(countRgba, bg),
          bgVsAppDiff: maxDiff(bg, rootBg),
          focusVisible: btn.matches(":focus-visible"),
          outlineWidth: bs.outlineWidth,
          outlineStyle: bs.outlineStyle,
          outlineOffset: bs.outlineOffset,
          outlineColor: toRgba(bs.outlineColor),
        };
      });
      const idleRow = list?.querySelector('a[href$="/sg-dp-6"]');
      const selectedRow = list?.querySelector('a[aria-current="page"]');
      const idleBg = idleRow ? composite(toRgba(getComputedStyle(idleRow).backgroundColor), rootBg) : rootBg;
      const selectedBg = selectedRow ? composite(toRgba(getComputedStyle(selectedRow).backgroundColor), rootBg) : rootBg;
      const idleTitle = idleRow?.querySelector("span.truncate");
      const idleTitleRgba = idleTitle ? composite(toRgba(getComputedStyle(idleTitle).color), idleBg) : fgColor;
      const idleTitleWeight = idleTitle ? Number(getComputedStyle(idleTitle).fontWeight) : 0;
      const firstHeader = headers[0] ?? null;
      return {
        rootBg,
        fgColor,
        cardBg,
        borderStrong,
        scrollerRect,
        headers,
        idleBg,
        idleBgLab: toLab(idleBg),
        selectedBg,
        idleTitleWeight,
        headerVsIdleBgDiff: firstHeader ? maxDiff(firstHeader.bg, idleBg) : 0,
        headerVsSelectedBgDiff: firstHeader ? maxDiff(firstHeader.bg, selectedBg) : 0,
        headerVsFgLabelDiff: firstHeader ? maxDiff(firstHeader.labelRgba, fgColor) : 0,
        headerVsIdleLabelDiff: firstHeader ? maxDiff(firstHeader.labelRgba, idleTitleRgba) : 0,
        overflow: { doc: document.documentElement.scrollWidth, client: document.documentElement.clientWidth },
      };
    });
  const deltaE = (lab1, lab2) => +Math.hypot(lab1[0] - lab2[0], lab1[1] - lab2[1], lab1[2] - lab2[2]).toFixed(2);

  await snap(page.locator("[data-fixture-root]"), { path: `${out}/sidebar-groups-${theme}-${view.name}.png`, animations: "disabled" });
  const resting = await measureState();
  const restingVisuals = await inspectVisualInvariants(page);

  // Measure ordinary session row hover ΔE on the same page as the hover baseline (desktop).
  let rowHoverDeltaE = 0;
  if (view.name === "desktop") {
    await page.locator('[data-audit-row="sidebar-groups"] a[href$="/sg-dp-6"]').hover();
    await page.waitForTimeout(80);
    const rowHovered = await measureState();
    rowHoverDeltaE = deltaE(resting.idleBgLab, rowHovered.idleBgLab);
  }

  // Hover state on the collapsed working group header (`demo-repo`).
  const demoHeader = page.locator('[data-audit-row="sidebar-groups"] button[aria-expanded]', { hasText: "demo-repo" }).first();
  await demoHeader.hover();
  await page.waitForTimeout(80);
  const hovered = await measureState();
  const hoveredVisuals = await inspectVisualInvariants(page);
  await snap(page.locator("[data-fixture-root]"), { path: `${out}/sidebar-groups-hover-${theme}-${view.name}.png`, animations: "disabled" });

  // Keyboard focus-visible state via Tab onto the first group header (with pinned row above).
  await page.mouse.move(0, 0);
  await page.locator('[data-fixture-root] input').focus();
  let focusedHeader = null;
  for (let i = 0; i < 8; i++) {
    await page.keyboard.press("Tab");
    const snapNow = await measureState();
    const hit = snapNow.headers.find((h) => h.focusVisible);
    if (hit) {
      focusedHeader = { header: hit, fgColor: snapNow.fgColor, scrollerRect: snapNow.scrollerRect };
      break;
    }
  }
  const focusedVisuals = await inspectVisualInvariants(page);
  await snap(page.locator("[data-fixture-root]"), { path: `${out}/sidebar-groups-focus-${theme}-${view.name}.png`, animations: "disabled" });

  // First-row GroupHeader focus case (no pinned session above): verify top 3px of focus halo is not clipped by scroller.
  await page.goto(`${base}ui-audit/index.html?fixture=sidebar-groups&pins=0&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector('[data-audit-row="sidebar-groups"] button[aria-expanded] [data-label]', { timeout: 5_000 });
  await page.locator('[data-fixture-root] input').focus();
  let firstRowFocus = null;
  for (let i = 0; i < 5; i++) {
    await page.keyboard.press("Tab");
    const snapNow = await measureState();
    const first = snapNow.headers[0];
    if (first?.focusVisible) {
      firstRowFocus = { header: first, fgColor: snapNow.fgColor, scrollerRect: snapNow.scrollerRect };
      break;
    }
  }
  const firstRowVisuals = await inspectVisualInvariants(page);
  await snap(page.locator("[data-fixture-root]"), { path: `${out}/sidebar-groups-focus-first-${theme}-${view.name}.png`, animations: "disabled" });

  // Helper to measure whichever focusable list item (SessionRow <a> or GroupHeader <button>) currently has :focus-visible.
  const measureActiveRowFocus = () =>
    page.evaluate(() => {
      const canvas = document.createElement("canvas");
      canvas.width = 1;
      canvas.height = 1;
      const ctx2d = canvas.getContext("2d", { willReadFrequently: true });
      const toRgba = (color) => {
        if (!color) return [0, 0, 0, 0];
        ctx2d.clearRect(0, 0, 1, 1);
        ctx2d.fillStyle = color;
        ctx2d.fillRect(0, 0, 1, 1);
        const [r, g, b, a] = ctx2d.getImageData(0, 0, 1, 1).data;
        return [r, g, b, +(a / 255).toFixed(4)];
      };
      const list = document.querySelector('[data-audit-row="sidebar-groups"]');
      if (!list) return null;
      const items = [...list.querySelectorAll("button[aria-expanded], a[href]")];
      const last = items[items.length - 1] ?? null;
      if (!last) return null;
      const lr = last.getBoundingClientRect();
      const sr = list.getBoundingClientRect();
      const ls = getComputedStyle(last);
      return {
        scrollHeight: list.scrollHeight,
        clientHeight: list.clientHeight,
        scrollTop: list.scrollTop,
        fgColor: toRgba(getComputedStyle(document.body).color),
        scrollerRect: { top: +sr.top.toFixed(1), left: +sr.left.toFixed(1), right: +sr.right.toFixed(1), bottom: +sr.bottom.toFixed(1) },
        header: {
          tag: last.tagName.toLowerCase(),
          text: (last.textContent ?? "").trim().slice(0, 48),
          focusVisible: last.matches(":focus-visible"),
          rect: { top: +lr.top.toFixed(1), left: +lr.left.toFixed(1), right: +lr.right.toFixed(1), bottom: +lr.bottom.toFixed(1) },
          outlineWidth: ls.outlineWidth,
          outlineStyle: ls.outlineStyle,
          outlineOffset: ls.outlineOffset,
          outlineColor: toRgba(ls.outlineColor),
        },
      };
    });

  // Last-row focus cases (scrolled overflowing list): SessionRow and collapsed GroupHeader must keep bottom 3px halo unclipped.
  const runLastRowFocus = async (expand, expectedTag, shotName) => {
    await page.goto(`${base}ui-audit/index.html?fixture=sidebar-groups&expand=${expand}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector('[data-audit-row="sidebar-groups"] button[aria-expanded] [data-label]', { timeout: 5_000 });
    await page.evaluate(() => {
      const list = document.querySelector('[data-audit-row="sidebar-groups"]');
      if (list) list.scrollTop = list.scrollHeight;
    });
    const prevItem = page.locator('[data-audit-row="sidebar-groups"] button[aria-expanded], [data-audit-row="sidebar-groups"] a[href]').nth(-2);
    await prevItem.focus();
    await page.keyboard.press("Tab");
    await page.waitForTimeout(60);
    const snapLast = await measureActiveRowFocus();
    const visualsLast = await inspectVisualInvariants(page);
    await snap(page.locator("[data-fixture-root]"), { path: `${out}/sidebar-groups-${shotName}-${theme}-${view.name}.png`, animations: "disabled" });
    return { snap: snapLast, visuals: visualsLast, expectedTag };
  };
  const lastSessionFocus = await runLastRowFocus("all", "a", "focus-last-session");
  const lastHeaderFocus = await runLastRowFocus("except-last", "button", "focus-last-header");

  const demoRest = resting.headers.find((h) => h.name === "demo-repo");
  const demoHover = hovered.headers.find((h) => h.name === "demo-repo");
  const groupHoverDeltaE = demoRest && demoHover ? deltaE(demoRest.bgLab, demoHover.bgLab) : 0;

  results.push({
    mode: "sidebar-groups",
    theme,
    viewport: view.name,
    resting,
    rowHoverDeltaE,
    groupHoverDeltaE,
    hoveredDemo: demoHover,
    focusedHeader,
    firstRowFocus,
  });

  const expectedNames = ["data-pipe", "demo-repo", "web-app", "mobile-kit", "ops-tools"];
  if (resting.headers.map((h) => h.name).join(",") !== expectedNames.join(",")) {
    fail("sidebar-groups.headers", resting.headers.map((h) => h.name), expectedNames);
  }
  for (const h of resting.headers) {
    if (h.allowColor) fail("sidebar-groups.allow-color", { name: h.name }, "group header must not carry data-allow-color");
    if (h.hasBorder || h.hasInsetStroke) {
      fail("sidebar-groups.resting-no-stroke", { name: h.name, hasBorder: h.hasBorder, boxShadow: h.boxShadow }, "no border or inset stroke at rest");
    }
    if (h.labelContrast < 4.5) fail("sidebar-groups.label-contrast", { name: h.name, contrast: h.labelContrast }, ">= 4.5:1");
    if (h.folderContrast < 4.5) fail("sidebar-groups.icon-contrast", { name: h.name, contrast: h.folderContrast }, ">= 4.5:1");
    if (h.countContrast < 4.5) fail("sidebar-groups.count-contrast", { name: h.name, contrast: h.countContrast }, ">= 4.5:1");
    if (h.bgVsAppDiff < 6) fail("sidebar-groups.bg-vs-app", { name: h.name, diff: h.bgVsAppDiff }, "distinct surface from sidebar app bg");
    if (h.labelWeight < 600) fail("sidebar-groups.label-weight", { name: h.name, weight: h.labelWeight }, ">= 600 semibold");
    if (h.scrollW > h.clientW) fail("sidebar-groups.header-overflow", { name: h.name, scrollW: h.scrollW, clientW: h.clientW }, "scrollWidth <= clientWidth");
  }
  const webAppRest = resting.headers.find((h) => h.name === "web-app");
  if (!demoRest || demoRest.expanded !== "false" || demoRest.edge !== "working" || demoRest.working !== "1") {
    fail("sidebar-groups.collapsed-working", demoRest, "collapsed demo-repo keeps working edge and badge");
  }
  if (!webAppRest || webAppRest.expanded !== "false" || webAppRest.edge !== "unread" || webAppRest.unread !== "4") {
    fail("sidebar-groups.collapsed-unread", webAppRest, "collapsed web-app keeps unread edge and count");
  }
  if (resting.headerVsIdleBgDiff < 6) fail("sidebar-groups.vs-idle-row-bg", resting.headerVsIdleBgDiff, "group header bg distinct from idle session row");
  if (resting.headerVsSelectedBgDiff < 6) fail("sidebar-groups.vs-selected-row-bg", resting.headerVsSelectedBgDiff, "group header bg distinct from selected session row");
  if (resting.headerVsFgLabelDiff > 2) fail("sidebar-groups.label-neutral-fg", resting.headerVsFgLabelDiff, "group header label uses neutral fg ink");
  if (resting.idleTitleWeight !== 400) fail("sidebar-groups.idle-title-weight", resting.idleTitleWeight, "400 regular on idle session title");

  if (view.name === "desktop") {
    const channelDiff = (a, b) => Math.max(Math.abs(a[0] - b[0]), Math.abs(a[1] - b[1]), Math.abs(a[2] - b[2]));
    if (!demoHover || groupHoverDeltaE <= 0 || channelDiff(demoHover.bg, hovered.cardBg) > 2) {
      fail("sidebar-groups.hover-surface", { groupHoverDeltaE, bg: demoHover?.bg, cardBg: hovered.cardBg }, "group header lifts to card bg on hover");
    }
    if (
      !demoHover ||
      !demoHover.hasInsetStroke ||
      demoHover.insetStrokeWidth !== 1 ||
      !demoHover.insetStrokeColor ||
      channelDiff(demoHover.insetStrokeColor, hovered.borderStrong) > 2
    ) {
      fail(
        "sidebar-groups.hover-stroke",
        { boxShadow: demoHover?.boxShadow, insetStrokeWidth: demoHover?.insetStrokeWidth, insetStrokeColor: demoHover?.insetStrokeColor, borderStrong: hovered.borderStrong },
        "1px inset border-strong stroke appears on hover",
      );
    }
    if (!demoHover || demoHover.labelContrast < 4.5 || demoHover.folderContrast < 4.5 || demoHover.countContrast < 4.5) {
      fail("sidebar-groups.hover-contrast", { label: demoHover?.labelContrast, icon: demoHover?.folderContrast, count: demoHover?.countContrast }, "all >= 4.5:1 while hovered");
    }
  }

  const checkFocusRing = (idPrefix, entry) => {
    if (!entry) {
      fail(`${idPrefix}.visible`, null, "Tab reaches the group header with :focus-visible");
      return;
    }
    const { header: fh, fgColor, scrollerRect } = entry;
    const outlineDiff = Math.max(Math.abs(fh.outlineColor[0] - fgColor[0]), Math.abs(fh.outlineColor[1] - fgColor[1]), Math.abs(fh.outlineColor[2] - fgColor[2]));
    if (fh.outlineWidth !== "2px" || fh.outlineStyle !== "solid" || fh.outlineOffset !== "1px" || outlineDiff > 2) {
      fail(`${idPrefix}.ring`, fh, "2px solid fg outline with 1px offset");
    }
    const halo = parseFloat(fh.outlineWidth) + parseFloat(fh.outlineOffset);
    if (
      scrollerRect &&
      (fh.rect.top - halo < scrollerRect.top - 0.5 ||
        fh.rect.bottom + halo > scrollerRect.bottom + 0.5 ||
        fh.rect.left - halo < scrollerRect.left - 0.5 ||
        fh.rect.right + halo > scrollerRect.right + 0.5)
    ) {
      fail(`${idPrefix}.unclipped`, { rect: fh.rect, halo, scrollerRect }, "full 3px focus halo fits inside scroll container without clipping");
    }
  };
  checkFocusRing("sidebar-groups.focus", focusedHeader);
  checkFocusRing("sidebar-groups.focus-first", firstRowFocus);
  for (const [idPrefix, run] of [
    ["sidebar-groups.focus-last-session", lastSessionFocus],
    ["sidebar-groups.focus-last-header", lastHeaderFocus],
  ]) {
    if (!run.snap || run.snap.scrollHeight <= run.snap.clientHeight) {
      fail(`${idPrefix}.overflows`, run.snap ? { scrollHeight: run.snap.scrollHeight, clientHeight: run.snap.clientHeight } : null, "list overflows scroller so bottom clipping is exercised");
    }
    if (!run.snap || run.snap.header.tag !== run.expectedTag || !run.snap.header.focusVisible) {
      fail(`${idPrefix}.visible`, run.snap?.header ?? null, `Tab reaches last ${run.expectedTag} with :focus-visible`);
    } else {
      checkFocusRing(idPrefix, run.snap);
    }
  }

  if (resting.overflow.doc > resting.overflow.client) fail("sidebar-groups.overflow", resting.overflow, "strict scrollWidth <= clientWidth");
  for (const [phase, visuals] of [
    ["resting", restingVisuals],
    ["hover", hoveredVisuals],
    ["focus", focusedVisuals],
    ["focus-first", firstRowVisuals],
    ["focus-last-session", lastSessionFocus.visuals],
    ["focus-last-header", lastHeaderFocus.visuals],
  ]) {
    if (visuals.invalidRadiusShadow.length) fail(`sidebar-groups.${phase}.radius-shadow`, visuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
    if (visuals.invalidBorderW.length) fail(`sidebar-groups.${phase}.border-width`, visuals.invalidBorderW.slice(0, 5), "V3");
    if (visuals.invalidColor.length) fail(`sidebar-groups.${phase}.color`, visuals.invalidColor.slice(0, 5), "V4/V5");
  }

  await page.close();
}

/**
 * Parked queue head ("Restart & send") across all lifecycle states:
 * parked (2 background tasks + 0 background tasks), confirm dialog,
 * restarting (LiveDot + disabled remove), success (timed notice after row
 * leaves), failed (server error + retryable), and 30s timeout (amber notice +
 * session state re-read).
 */
async function auditQueueRestart(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "queue-restart", id, actual, expected });

  const openState = async (state, lang = "en") => {
    await page.goto(`${base}ui-audit/index.html?fixture=queue-restart&state=${state}&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector('[data-server-queue] [data-queue-restart]', { timeout: 5_000 });
    await page.waitForTimeout(80);
  };

  const confirmRestart = async () => {
    await page.locator('[data-queue-restart]').click();
    await page.waitForSelector('[role="dialog"]', { timeout: 5_000 });
    await page.locator('[role="dialog"] button[type="submit"]').click();
  };

  const measureQueue = () =>
    page.evaluate(() => {
      const queue = document.querySelector("[data-server-queue]");
      const directRows = queue ? [...queue.querySelectorAll(":scope > [data-queue-row]")] : [];
      const btn = queue?.querySelector("[data-queue-restart]") ?? null;
      const dropBtn = queue?.querySelector('[data-queue-row="parked"] button[title="remove from queue"]') ?? null;
      const status = queue?.querySelector("[data-parked-status]") ?? null;
      const reason = queue?.querySelector("[data-parked-reason]") ?? null;
      const notice = queue?.querySelector("[data-queue-notice-banner]") ?? null;
      const parkedRow = queue?.querySelector('[data-queue-row="parked"]') ?? null;
      const rect = (el) => {
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return { w: +r.width.toFixed(1), h: +r.height.toFixed(1), left: +r.left.toFixed(1), right: +r.right.toFixed(1) };
      };
      return {
        hasQueue: !!queue,
        directRowCount: directRows.length,
        restartBtn: btn
          ? {
              text: (btn.textContent ?? "").trim(),
              disabled: btn.disabled,
              busy: btn.getAttribute("aria-busy"),
              hasLiveDot: !!btn.querySelector('[data-live][data-shape="dot"]'),
              hasSpinner: !!btn.querySelector(".animate-spin"),
              radius: getComputedStyle(btn).borderTopLeftRadius,
              rect: rect(btn),
            }
          : null,
        dropBtn: dropBtn ? { disabled: dropBtn.disabled, rect: rect(dropBtn) } : null,
        statusText: status ? (status.textContent ?? "").trim() : null,
        hasReceiptBadge: !!parkedRow?.querySelector("[data-delivery]"),
        reasonText: reason ? (reason.textContent ?? "").trim() : null,
        hasSpinInParkedRow: !!queue?.querySelector('[data-queue-row="parked"] .animate-spin'),
        outerAwaitingNotices: [...document.querySelectorAll('[data-signal="waiting"]')].filter((el) => !queue?.contains(el)).length,
        notice: notice
          ? {
              tone: notice.getAttribute("data-queue-notice-banner"),
              text: (notice.textContent ?? "").trim(),
              insideParkedRow: !!parkedRow?.contains(notice),
              fontFamily: getComputedStyle(notice).fontFamily,
              rect: rect(notice),
            }
          : null,
        queueOverflow: queue ? { scrollWidth: queue.scrollWidth, clientWidth: queue.clientWidth } : null,
        docOverflow: { scrollWidth: document.documentElement.scrollWidth, clientWidth: document.documentElement.clientWidth },
        stateReads: window.__queueRestartStateReads ?? 0,
      };
    });

  const checkCommon = async (tag, m) => {
    if (m.docOverflow.scrollWidth > m.docOverflow.clientWidth) {
      fail(`queue-restart.${tag}.doc-overflow`, m.docOverflow, "strict scrollWidth <= clientWidth");
    }
    if (m.queueOverflow && m.queueOverflow.scrollWidth > m.queueOverflow.clientWidth) {
      fail(`queue-restart.${tag}.queue-overflow`, m.queueOverflow, "strict queue scrollWidth <= clientWidth");
    }
    const visuals = await inspectVisualInvariants(page, { only: "[data-server-queue], [data-server-queue] *" });
    if (visuals.invalidRadiusShadow.length) fail(`queue-restart.${tag}.radius-shadow`, visuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
    if (visuals.invalidBorderW.length) fail(`queue-restart.${tag}.border-width`, visuals.invalidBorderW.slice(0, 5), "V3");
    if (visuals.invalidColor.length) fail(`queue-restart.${tag}.color`, visuals.invalidColor.slice(0, 5), "V4/V5");
  };

  const snapState = {};

  // 1. Parked (2 background tasks) + confirm dialog check
  await openState("parked");
  const parked = await measureQueue();
  snapState.parked = parked;
  await checkCommon("parked", parked);
  if (parked.directRowCount <= 0) fail("queue-restart.parked.scope-count", parked.directRowCount, "> 0 :scope > [data-queue-row]");
  if (parked.outerAwaitingNotices !== 0) fail("queue-restart.parked.no-duplicate-notice", parked.outerAwaitingNotices, "0 outer awaiting-background notices");
  if (!parked.restartBtn || !parked.restartBtn.text.includes("Restart & send")) {
    fail("queue-restart.parked.button-text", parked.restartBtn, "Restart & send visible label");
  }
  if (parked.restartBtn && parked.restartBtn.radius !== "4px") {
    fail("queue-restart.parked.button-radius", parked.restartBtn.radius, "4px (rounded-sm)");
  }
  const minBtnH = view.name === "mobile" ? 35.5 : 23.5;
  if (parked.restartBtn && parked.restartBtn.rect.h < minBtnH) {
    fail("queue-restart.parked.button-height", parked.restartBtn.rect, `>= ${minBtnH}px`);
  }
  if (parked.dropBtn && view.name === "mobile" && (parked.dropBtn.rect.h < 35.5 || parked.dropBtn.rect.w < 35.5)) {
    fail("queue-restart.parked.drop-touch-size", parked.dropBtn.rect, ">= 36x36px on touch");
  }
  if (!parked.statusText || !parked.statusText.includes("waiting on background") || parked.statusText.includes("accepted") || parked.hasReceiptBadge) {
    fail("queue-restart.parked.status", { statusText: parked.statusText, hasReceiptBadge: parked.hasReceiptBadge }, "waiting on background (not accepted)");
  }
  if (!parked.reasonText || !parked.reasonText.includes("permission acceptEdits → plan") || !parked.reasonText.includes("2 background tasks")) {
    fail("queue-restart.parked.reason", parked.reasonText, "visible reason naming permission diff and 2 background tasks");
  }
  await snap(page, { path: `${out}/queue-restart-parked-${theme}-${view.name}.png` });

  // Open confirm dialog on parked (0 scheduled tasks: must NOT mention scheduled tasks)
  await page.locator("[data-queue-restart]").click();
  await page.waitForSelector('[role="dialog"]', { timeout: 5_000 });
  await page.waitForTimeout(80);
  const confirmNoSchedText = await page.evaluate(() => (document.querySelector('[role="dialog"]')?.textContent ?? "").trim());
  snapState.confirmNoSchedText = confirmNoSchedText;
  if (!confirmNoSchedText.includes("2 background tasks") || /scheduled task/i.test(confirmNoSchedText)) {
    fail("queue-restart.confirm.no-scheduled", confirmNoSchedText, "confirm dialog names 2 background tasks and omits scheduled tasks when scheduled === 0");
  }

  // Open confirm dialog on confirm state (2 background tasks + 1 scheduled task)
  await openState("confirm");
  await page.locator("[data-queue-restart]").click();
  await page.waitForSelector('[role="dialog"]', { timeout: 5_000 });
  await page.waitForTimeout(80);
  const confirmText = await page.evaluate(() => (document.querySelector('[role="dialog"]')?.textContent ?? "").trim());
  snapState.confirmText = confirmText;
  if (!confirmText.includes("2 background tasks") || !confirmText.includes("1 scheduled task")) {
    fail("queue-restart.confirm.text", confirmText, "confirm dialog names 2 background tasks and 1 scheduled task");
  }
  await snap(page, { path: `${out}/queue-restart-confirm-${theme}-${view.name}.png` });

  // 2. Parked with 0 background tasks
  await openState("parked-zero");
  const parkedZero = await measureQueue();
  snapState.parkedZero = parkedZero;
  await checkCommon("parked-zero", parkedZero);
  if (!parkedZero.reasonText || !parkedZero.reasonText.includes("finishing subtask") || /0 background/.test(parkedZero.reasonText)) {
    fail("queue-restart.parked-zero.reason", parkedZero.reasonText, "finishing subtask wrap-up wording without '0 background'");
  }
  await snap(page, { path: `${out}/queue-restart-parked-zero-${theme}-${view.name}.png` });

  // 3. Dropping (DELETE in flight: buttons disabled, keeps Restart & send + waiting badge + parked reason)
  await openState("dropping");
  await page.locator('[data-queue-row="parked"] button[title="remove from queue"]').click();
  await page.waitForSelector('[data-queue-restart][disabled]', { timeout: 5_000 });
  await page.waitForTimeout(80);
  const dropping = await measureQueue();
  snapState.dropping = dropping;
  await checkCommon("dropping", dropping);
  if (
    !dropping.restartBtn ||
    !dropping.restartBtn.text.includes("Restart & send") ||
    !dropping.restartBtn.disabled ||
    dropping.restartBtn.hasLiveDot ||
    !dropping.dropBtn?.disabled ||
    !dropping.statusText?.includes("waiting on background") ||
    !dropping.reasonText?.includes("2 background tasks")
  ) {
    fail("queue-restart.dropping.state", dropping, "DELETE in flight disables buttons without showing Restarting… or hiding waiting status");
  }
  await snap(page, { path: `${out}/queue-restart-dropping-${theme}-${view.name}.png` });

  // 4. Restarting (in flight: LiveDot + Restarting… + disabled remove + restarting reason line, no animate-spin)
  await openState("restarting");
  await confirmRestart();
  await page.waitForSelector('[data-queue-restart][aria-busy="true"]', { timeout: 5_000 });
  await page.waitForTimeout(80);
  const restarting = await measureQueue();
  snapState.restarting = restarting;
  await checkCommon("restarting", restarting);
  if (
    !restarting.restartBtn ||
    !restarting.restartBtn.text.includes("Restarting…") ||
    !restarting.restartBtn.disabled ||
    !restarting.restartBtn.hasLiveDot ||
    restarting.hasSpinInParkedRow ||
    restarting.statusText !== null ||
    !restarting.reasonText?.includes("restarting — the session is coming back")
  ) {
    fail("queue-restart.restarting.state", restarting, "disabled Restarting… button with LiveDot, restarting reason line, no spinning SVG, and waiting badge hidden");
  }
  if (!restarting.dropBtn?.disabled) {
    fail("queue-restart.restarting.drop-disabled", restarting.dropBtn, "remove button disabled while restarting");
  }
  await snap(page, { path: `${out}/queue-restart-restarting-${theme}-${view.name}.png` });

  // 4. Success (row disappears, timed confirmation stays in place)
  await openState("success");
  await confirmRestart();
  await page.waitForSelector('[data-queue-notice-banner="ok"]', { timeout: 5_000 });
  await page.waitForFunction(() => document.querySelectorAll('[data-queue-row="parked"]').length === 0, undefined, { timeout: 5_000 });
  await page.waitForTimeout(80);
  const success = await measureQueue();
  snapState.success = success;
  await checkCommon("success", success);
  if (success.directRowCount !== 0 || !success.notice || success.notice.tone !== "ok" || !success.notice.text.includes("Restarted — message sent")) {
    fail("queue-restart.success.state", success, "parked row gone and ok notice visible");
  }
  await snap(page, { path: `${out}/queue-restart-success-${theme}-${view.name}.png` });

  // 5. Failed (localized prefix + server error in body sans font directly under parked row, button retryable)
  await openState("failed");
  await confirmRestart();
  await page.waitForSelector('[data-queue-notice-banner="danger"]', { timeout: 5_000 });
  await page.waitForTimeout(80);
  const failed = await measureQueue();
  snapState.failed = failed;
  await checkCommon("failed", failed);
  if (
    !failed.notice ||
    failed.notice.tone !== "danger" ||
    !failed.notice.insideParkedRow ||
    /mono/i.test(failed.notice.fontFamily) ||
    !failed.notice.text.includes("Restart failed: session process did not exit within 15s") ||
    !failed.restartBtn ||
    failed.restartBtn.disabled
  ) {
    fail("queue-restart.failed.state", failed, "body-font Restart failed: error under parked row and Restart & send re-enabled");
  }
  await snap(page, { path: `${out}/queue-restart-failed-${theme}-${view.name}.png` });

  // 6. 30s timeout (amber notice under parked row, button stays Restarting… & × disabled, session state re-read)
  await openState("timeout");
  const readsBefore = await page.evaluate(() => window.__queueRestartStateReads ?? 0);
  await confirmRestart();
  await page.waitForSelector('[data-queue-notice-banner="warn"]', { timeout: 5_000 });
  await page.waitForTimeout(80);
  const timedOut = await measureQueue();
  snapState.timeout = { ...timedOut, readsBefore };
  await checkCommon("timeout", timedOut);
  if (
    !timedOut.notice ||
    timedOut.notice.tone !== "warn" ||
    !timedOut.notice.insideParkedRow ||
    !timedOut.notice.text.includes("Still restarting — check the session status") ||
    !timedOut.restartBtn?.disabled ||
    !timedOut.restartBtn?.text.includes("Restarting…") ||
    !timedOut.dropBtn?.disabled ||
    !timedOut.reasonText?.includes("restarting — the session is coming back") ||
    timedOut.stateReads <= readsBefore
  ) {
    fail("queue-restart.timeout.state", { timedOut, readsBefore }, "amber timeout notice under parked row, restarting reason line, buttons remain locked as Restarting…, and state re-read triggered");
  }
  await snap(page, { path: `${out}/queue-restart-timeout-${theme}-${view.name}.png` });

  results.push({ mode: "queue-restart", theme, viewport: view.name, ...snapState });
  await page.close();
}

  return {
    auditNewChat,
    auditSessionOpening,
    auditNoCopy,
    auditSessionFromCopy,
    auditSessionList,
    auditSidebarGroups,
    auditSearchLazyFold,
    auditAcpPermission,
    auditPermissionPending,
    auditToolUse,
    auditCrossSession,
    auditMcpNotice,
    auditMessageImages,
    auditComposerLayout,
    auditTranscriptCards,
    auditSessionMobile,
    auditQueueRestart,
  };
}
