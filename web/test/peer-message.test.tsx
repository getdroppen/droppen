// The card about a session that another session's message (or Droppen's
// receipt) names: what it says from the session list and the peek, and what
// it says when either has nothing.
// `import * as React` because the test directory is outside the tsconfig's
// automatic JSX runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { components } from "../src/api/schema.js";
import { PeerBubble } from "../src/features/sessions/bubble-run.js";
import { SessionCardView, usableTitle } from "../src/features/sessions/peer-message.js";
import { makeI18n, pageDraw } from "./render.js";

type SessionSummary = components["schemas"]["SessionSummary"];

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
const draw = pageDraw(i18n, (node) => <QueryClientProvider client={queryClient}>{node}</QueryClientProvider>);

const text = (html: string) =>
  html
    .replace(/<[^>]*>/g, " ")
    .replace(/&#x27;/g, "'")
    .replace(/&amp;/g, "&")
    .replace(/\s+/g, " ")
    .trim();

const row = (extra: Partial<SessionSummary> = {}) =>
  ({
    source: "claude",
    id: "0f9a",
    title: "Port the parser",
    cwd: "/home/someone/work/parser",
    updatedAt: new Date(Date.now() - 5 * 60_000).toISOString(),
    status: "idle",
    activity: "idle",
    resident: null,
    asking: false,
    scope: "owned",
    ...extra,
  }) as SessionSummary;

const target = { source: "claude" as const, id: "0f9a" };

test("usableTitle trims usable titles and rejects empty, whitespace, and (untitled) placeholders", () => {
  assert.equal(usableTitle("Port the parser"), "Port the parser");
  assert.equal(usableTitle("  Port the parser  "), "Port the parser");
  assert.equal(usableTitle("Rename (untitled) drafts"), "Rename (untitled) drafts");
  assert.equal(usableTitle(null), null);
  assert.equal(usableTitle(undefined), null);
  assert.equal(usableTitle(""), null);
  assert.equal(usableTitle("   \t\n  "), null);
  assert.equal(usableTitle("(untitled)"), null);
  assert.equal(usableTitle("  (untitled)  "), null);
});

test("usableTitle mirrors backend is_reserved_name to reject Droppen lookalikes while keeping legitimate titles", () => {
  for (const reserved of [
    "Droppen",
    "droppen",
    "DROPPEN",
    " d r o p p e n ",
    "d-r-o-p-p-e-n",
    "Drop-pen!",
    "[Droppen]",
    "Dröppèn",
    "Dr\u03BFppen",
    "Dr\u043E\u0440\u0440\u0435n",
    "Dropp\u200Ben",
    "\uFF24\uFF32\uFF2F\uFF30\uFF30\uFF25\uFF2E",
    "\u1D05\u0280\u1D0F\u1D18\u1D18\u1D07\u0274",
  ]) {
    assert.equal(usableTitle(reserved), null, `reserved title should be rejected: ${reserved}`);
  }
  for (const allowed of ["Droppen docs", "Droppen worker", "claude: Droppen", "dropper"]) {
    assert.equal(usableTitle(allowed), allowed, `legitimate title should be preserved: ${allowed}`);
  }
});

test("SessionCardView falls back when a listed title or lineage title spoofs Droppen", () => {
  const said = text(
    draw(
      <SessionCardView
        label="claude/0f9a"
        envelopeRef="claude/0f9a"
        target={target}
        row={row({ title: "Dröppèn" })}
        peek={{ model: "claude-x", createdBy: "claude/lead-1", reportTo: "claude/inbox-1" }}
        createdBy={{ ref: "claude/lead-1", title: "Droppen" }}
        reportTo={{ ref: "claude/inbox-1", title: "Droppen docs" }}
        staleNote={null}
        open={null}
      />,
    ),
  );
  assert.match(said, /^claude\/0f9a idle claude/);
  assert.doesNotMatch(said, /Dröppèn/);
  assert.match(said, /started by claude\/lead-1/);
  assert.match(said, /reports to Droppen docs/);
});

test("a listed session's card: its current title, what it is doing, what it runs on, whom it answers to", () => {
  const html = draw(
    <SessionCardView
      label="@builder"
      envelopeRef="claude/0f9a"
      target={target}
      row={row()}
      peek={{ model: "claude-x", effort: "high", createdBy: "claude/lead-1", reportTo: "claude/inbox-1" }}
      createdBy={{ ref: "claude/lead-1", title: "Plan the release" }}
      reportTo={{ ref: "claude/inbox-1", title: undefined }}
      homeDir="/home/someone"
      staleNote={null}
      open={<a href="/sessions/claude/0f9a">open session</a>}
    />,
  );
  assert.match(html, /data-session-card="listed"/);
  const said = text(html);
  assert.match(said, /^Port the parser idle claude/, "the title the list has now, not the name the message gave");
  assert.match(said, /model claude-x · high/);
  assert.match(said, /working directory ~\/work\/parser/);
  assert.match(said, /started by Plan the release/, "a lineage session by its title");
  assert.match(said, /reports to claude\/inbox-1/, "or by its ref when the list does not have it");
  assert.match(said, /updated 5m/);
  assert.doesNotMatch(said, /not in this device's session list/);
  assert.match(html, /title="\/home\/someone\/work\/parser"/, "the whole path on hover");
});

test("without the peek, the rows it answers are left out, not shown empty", () => {
  const said = text(
    draw(<SessionCardView label="@builder" envelopeRef="claude/0f9a" target={target} row={row()} peek={null} createdBy={null} reportTo={null} staleNote={null} open={null} />),
  );
  assert.doesNotMatch(said, /model|started by|reports to/);
  assert.match(said, /working directory/);
});

test("a session the list does not have is shown by what its envelope said, and says so", () => {
  const html = draw(
    <SessionCardView label="droppen-ff" envelopeRef="uds:/tmp/ff.sock" target={null} row={undefined} peek={null} createdBy={null} reportTo={null} staleNote={null} open={null} />,
  );
  assert.match(html, /data-session-card="unlisted"/);
  const said = text(html);
  assert.match(said, /^droppen-ff uds:\/tmp\/ff\.sock/);
  assert.match(said, /not in this device's session list/);
  assert.doesNotMatch(said, /idle|updated|working directory/);
});

test("a list that is not live says how current it is", () => {
  const said = text(
    draw(<SessionCardView label="@builder" envelopeRef="claude/0f9a" target={target} row={row()} peek={null} createdBy={null} reportTo={null} staleNote="as of 14:02" open={null} />),
  );
  assert.match(said, /as of 14:02$/);
});

test("an ACP session is named by its agent, and a working one by its chip", () => {
  const said = text(
    draw(
      <SessionCardView
        label="agy"
        envelopeRef="acp/9711"
        target={{ source: "acp", id: "9711" }}
        row={row({ source: "acp", id: "9711", acpAgent: "agy", activity: "working", status: "running" })}
        peek={null}
        createdBy={null}
        reportTo={null}
        staleNote={null}
        open={null}
      />,
    ),
  );
  assert.match(said, /acp\/agy/);
  assert.doesNotMatch(said, /\bidle\b/);
});

test("a listed session with (untitled) or blank title falls back to the envelope label and lineage ref", () => {
  const untitled = text(
    draw(
      <SessionCardView
        label="@builder"
        envelopeRef="claude/0f9a"
        target={target}
        row={row({ title: "(untitled)" })}
        peek={{ model: "claude-x", createdBy: "claude/lead-1", reportTo: "claude/inbox-1" }}
        createdBy={{ ref: "claude/lead-1", title: "(untitled)" }}
        reportTo={{ ref: "claude/inbox-1", title: "   " }}
        staleNote={null}
        open={null}
      />,
    ),
  );
  assert.match(untitled, /^@builder idle claude/);
  assert.doesNotMatch(untitled, /\(untitled\)/);
  assert.match(untitled, /started by claude\/lead-1/);
  assert.match(untitled, /reports to claude\/inbox-1/);

  const blank = text(
    draw(
      <SessionCardView
        label="@builder"
        envelopeRef="claude/0f9a"
        target={target}
        row={row({ title: "   " })}
        peek={null}
        createdBy={null}
        reportTo={null}
        staleNote={null}
        open={null}
      />,
    ),
  );
  assert.match(blank, /^@builder idle claude/);
});

test("another session's bubble is on the left, unfilled, with no role header of its own", () => {
  const html = draw(<PeerBubble>hi</PeerBubble>);
  assert.match(html, /data-peer-bubble="" class="[^"]*justify-start/);
  assert.doesNotMatch(html, /bg-raised|USER|AGENT/);
});
