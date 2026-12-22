import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, createRootRoute, createRouter, RouterContextProvider } from "@tanstack/react-router";
import { jsdomFragment } from "./jsdom.js";
import * as React from "react";
import { createResident, createSessionSummary, type SessionSummary } from "../fixtures/datasets/sessions.js";
import { GroupHeader, SessionRow } from "../src/features/sessions/sessions-layout.js";
import { ja } from "../src/i18n/ja.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { makeI18n, pageDraw } from "./render.js";

const router = createRouter({ routeTree: createRootRoute(), history: createMemoryHistory() });
const queryClient = new QueryClient();
const draw = pageDraw(
  makeI18n({
    lng: "en",
    resources: { en: { translation: {} }, "zh-CN": { translation: zhCN }, "zh-TW": { translation: zhTW }, ja: { translation: ja } },
  }),
  (node) => (
    <QueryClientProvider client={queryClient}>
      <RouterContextProvider router={router}>{node}</RouterContextProvider>
    </QueryClientProvider>
  ),
);
const mark = '[data-activity="background"]';

function session(id: string, over: Partial<SessionSummary>) {
  return createSessionSummary({ id, source: "claude", title: id, ...over });
}

const background = session("bench", { status: "waiting", activity: "background", resident: createResident({ background: 5 }) });
const working = session("build", { status: "running", activity: "working", resident: createResident({ background: 2 }) });
const queued = session("test", { status: "running", activity: "queued", resident: createResident({ queued: 1, background: 3 }) });
const asking = { ...working, id: "question", asking: true };

function header(list: SessionSummary[], isOpen: boolean, lang = "en") {
  return jsdomFragment(draw(
    <GroupHeader dir="/demo" collapseKey="owned:/demo" list={list} isOpen={isOpen} onToggle={() => {}} />,
    lang,
  ));
}

function row(summary: SessionSummary) {
  return jsdomFragment(draw(<SessionRow session={summary} dirLabel="/demo" nested />));
}

function titleLine(view: DocumentFragment, title: string) {
  const line = view.querySelector("a > div:first-of-type");
  assert.ok(line && line.textContent?.includes(title));
  return line;
}

test("expanded and folded headings count each background session once, independently of work and unread", () => {
  const sessions = [{ ...background, unreadCount: 4 }, working, queued, asking, session("done", { status: "waiting" })];
  for (const open of [true, false]) {
    const group = header(sessions, open, "zh-CN");
    assert.equal(group.querySelector('[data-activity="working"]')?.textContent, "2");
    assert.equal(group.querySelector('[data-activity="asking"]')?.textContent, "1");
    assert.equal(group.querySelector("[data-unread]")?.textContent, "4");
    assert.equal(group.querySelector(mark)?.textContent, "4");
    assert.equal(group.querySelector(mark)?.getAttribute("title"), "4 个会话有后台任务");
    assert.equal(group.querySelector(mark + " [data-live]"), null);
    assert.equal(group.querySelector("[data-edge]")?.getAttribute("data-edge"), open ? undefined : "asking");
  }
});

test("background alone needs no live dot or edge, even without a resident count", () => {
  const group = header([{ ...background, resident: null }], false);
  assert.equal(group.querySelector(mark)?.getAttribute("title"), "1 session has background tasks");
  assert.equal(group.querySelector("[data-live], [data-edge], [data-activity=working]"), null);
  const pure = row(background);
  assert.equal(pure.querySelectorAll(mark).length, 1);
  assert.equal(titleLine(pure, background.title).querySelector(mark)?.textContent, "background 5");
  assert.equal(pure.querySelector("[data-live], [data-edge]"), null);
});

test("a background-only row uses the English singular title for one task", () => {
  const title = (count: number) =>
    row({ ...background, resident: createResident({ background: count }) }).querySelector(mark)?.getAttribute("title");
  assert.equal(title(1), "1 background task still running");
  assert.equal(title(2), "2 background tasks still running");
});

test("the heading explains the session count in each language", () => {
  for (const [lang, title] of Object.entries({
    en: "2 sessions have background tasks",
    "zh-CN": "2 个会话有后台任务",
    "zh-TW": "2 個工作階段有背景工作",
    ja: "2 件のセッションでバックグラウンドタスクが実行中",
  })) {
    assert.equal(header([working, queued], true, lang).querySelector(mark)?.getAttribute("title"), title);
  }
});

test("a question can take the main badge even when only the background activity is known", () => {
  const view = row({ ...background, resident: null, asking: true });
  assert.ok(view.querySelector('[data-activity="asking"]'));
  assert.equal(view.querySelector(mark)?.getAttribute("title"), "background");
  assert.equal(view.querySelector(mark)?.textContent, "");
});

for (const [kind, summary] of Object.entries({ working, queued, asking })) {
  test(`${kind} rows show activity, background tasks and unread together on the title line`, () => {
    const view = row({ ...summary, unreadCount: 7 });
    const line = titleLine(view, summary.title);
    const primary = line.querySelector(`[data-activity="${kind}"]`);
    const secondary = line.querySelector(mark);
    assert.ok(primary && secondary);
    assert.equal(primary.nextElementSibling, secondary);
    assert.equal(secondary.nextElementSibling?.getAttribute("data-unread"), "7");
    assert.equal(secondary.textContent, String(summary.resident?.background));
    assert.equal(secondary.querySelector("[data-live]"), null);
    assert.equal(view.querySelectorAll(mark).length, 1);
    assert.equal(view.querySelector("[data-edge]")?.getAttribute("data-edge"), kind === "asking" ? "asking" : "working");
  });
}

test("the last task finishing clears both marks while the turn keeps working", () => {
  const updated = { ...working, resident: createResident({ background: 0 }) };
  for (const view of [header([updated], true), row(updated)]) {
    assert.equal(view.querySelector(mark), null);
    assert.ok(view.querySelector('[data-activity="working"]'));
  }
});

test("agy and acp working sessions with background commands link to the sidebar row and folder badges", () => {
  for (const source of ["agy", "acp"] as const) {
    const waiting = createSessionSummary({
      id: `${source}-wait`,
      source,
      title: `${source} waiting`,
      status: "running",
      activity: "working",
      resident: createResident({ phase: "working", background: 2, queued: 1 }),
    });
    const rowView = row(waiting);
    assert.ok(rowView.querySelector('[data-activity="working"]'), `${source}: keeps primary working badge`);
    assert.equal(rowView.querySelector(mark)?.textContent, "2", `${source}: shows secondary background count`);
    const groupView = header([waiting], true, "zh-CN");
    assert.equal(groupView.querySelector(mark)?.textContent, "1", `${source}: folder heading counts waiting session`);
  }
});
