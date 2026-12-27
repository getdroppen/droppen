import assert from "node:assert/strict";
import test from "node:test";
import i18next from "i18next";
import { createClock, FIXED_NOW_MS } from "../fixtures/datasets/common.js";
import { createMockServer } from "../fixtures/mock-transport.js";
import { TOUR_SERVER } from "../fixtures/tour/content.js";
import { createTourAppState } from "../fixtures/tour/state.js";

const HAN = /\p{Script=Han}/u;

/** Every session of the tour, on all three computers, as the pictures of `language` have it. */
async function tourSessions(language: string) {
  await i18next.init({ lng: language });
  const state = createTourAppState(createClock(FIXED_NOW_MS));
  return { state, sessions: [...state.sessions.values(), ...(state.gateway ?? []).flatMap((device) => device.sessions)] };
}

test("the tour's pictures have one language each: no Chinese in the English ones, and every title Chinese in the others", async () => {
  const english = await tourSessions("en");
  assert.equal(english.sessions.length, 12);
  assert.doesNotMatch(JSON.stringify([english.sessions, english.state.terminalReplays, english.state.screens]), HAN);

  const chinese = await tourSessions("zh-CN");
  assert.deepEqual(
    chinese.sessions.filter((s) => !HAN.test(s.summary.title ?? "")).map((s) => s.summary.id),
    [],
  );
});

test("the mock gateway lists the account's other computers and hands out their sessions", async () => {
  const { state } = await tourSessions("en");
  const mock = createMockServer(state, { replyDelayMs: 0 });
  try {
    const socket = mock.transport.openSocket("/api/agg/ws");
    const frames: Record<string, unknown>[] = [];
    socket.onmessage = (event) => frames.push(JSON.parse(String(event.data)));
    await new Promise<void>((resolve) => {
      socket.onopen = () => resolve();
    });
    socket.send(JSON.stringify({ t: "sub", s: 1, machine: TOUR_SERVER.id, name: { kind: "index" } }));
    socket.send(JSON.stringify({ t: "sub", s: 2, machine: "m-unknown", name: { kind: "index" } }));
    await new Promise((resolve) => setTimeout(resolve, 0));
    assert.deepEqual(
      frames.map((frame) => frame.t),
      ["dir", "copy", "missing"],
    );
    assert.equal(mock.diagnostics().length, 0);
  } finally {
    mock.dispose();
  }
});
