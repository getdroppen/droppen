// The form of a task that sends a message, without its controls.
import assert from "node:assert/strict";
import test from "node:test";
import { createClock } from "../fixtures/datasets/common.js";
import { createScheduleFixture, type Schedule } from "../fixtures/datasets/schedules.js";
import type { SendMessageSchedule } from "../src/features/schedule/approval-model.js";
import { losesRecurring, momentOf, timeProblem } from "../src/features/schedule/editor/editor-model.js";
import {
  copyMessage,
  createMessageBody,
  isTooLong,
  MESSAGE_LIMIT,
  messageOf,
  newMessage,
  updateMessageBody,
} from "../src/features/schedule/editor/message-model.js";

const MINUTE = 60_000;
const now = Date.now();
const all = createScheduleFixture(createClock()).list.schedules as Schedule[];
const standup = { ...all.find((s) => s.id === "sched-standup-note")!, notifyOnFailure: "codex/x", maxRuns: 9 } as SendMessageSchedule;

test("a new one is for the next whole hour that is not about to strike, whatever the minute", () => {
  for (let minute = 0; minute < 60; minute++) {
    const at = new Date(2027, 5, 15, 23, minute, 30).getTime();
    const { when } = newMessage("claude/a", at);
    const ahead = Date.parse(when.at) - at;
    assert.equal(when.kind, "once");
    assert.equal(new Date(when.at).getMinutes(), 0, String(minute));
    assert.ok(ahead > 14 * MINUTE && ahead <= 75 * MINUTE, `${minute}: ${ahead / MINUTE} min`);
  }
});

test("what is sent for a new one: its session, what it says, and nothing a session would be started with", () => {
  const form = newMessage("claude/a", now);
  const body = createMessageBody({ ...form, message: "\n Read it.\n Then fix it. \n" });
  assert.deepEqual(body, {
    name: "Read it.",
    trigger: { at: momentOf(form.when.at) },
    action: { kind: "send_message", target: "claude/a", message: "Read it.\n Then fix it." },
  });
  const skip = createMessageBody({ ...form, message: "x", ifBusy: "skip", notifyOnFailure: "codex/b" });
  assert.deepEqual(skip.action, { kind: "send_message", target: "claude/a", message: "x", ifBusy: "skip" });
  assert.equal(skip.notifyOnFailure, "codex/b");
  assert.equal("overlap" in skip, false, "the device refuses it");
});

test("a change sends what was changed; the action goes whole, over what it is now", () => {
  const form = messageOf(standup);
  assert.equal(updateMessageBody(form, standup, standup), null);
  assert.deepEqual(updateMessageBody({ ...form, maxRuns: "" }, standup, standup), { maxRuns: 0 });
  assert.deepEqual(updateMessageBody({ ...form, notifyOnFailure: "" }, standup, standup), { notifyOnFailure: "" }, "null would change nothing");
  const latest = { ...standup, action: { ...standup.action, target: "codex/moved" } } as SendMessageSchedule;
  assert.deepEqual(updateMessageBody({ ...form, ifBusy: "skip" }, standup, latest), {
    action: { kind: "send_message", target: "codex/moved", message: standup.action.message, ifBusy: "skip" },
  });
});

test("back to waiting in the queue is a change like another", () => {
  const skips = { ...standup, action: { ...standup.action, ifBusy: "skip" } } as SendMessageSchedule;
  const body = updateMessageBody({ ...messageOf(skips), ifBusy: "queue" }, skips, skips);
  assert.deepEqual(body, { action: { kind: "send_message", target: standup.action.target, message: standup.action.message } }, "left out, it is the device's default");
});

test("a copy of a single one whose time has passed is given one ahead", () => {
  const past = { ...standup, trigger: { at: new Date(now - 60 * MINUTE).toISOString() } } as SendMessageSchedule;
  const form = copyMessage(past, "again", now);
  assert.equal(form.name, "again");
  assert.equal(form.message, standup.action.message);
  assert.ok(Date.parse(form.when.at) > now);
});

test("a new one left open past its time is not saved for the past; one that has that time already is", () => {
  const form = newMessage("claude/a", now - 24 * 60 * MINUTE);
  assert.equal(timeProblem(form, null, now), "that time has already passed");
  assert.equal(timeProblem(form, form, now), null, "paused past its time, it can still be given another name");
});

test("made a one-time task meanwhile: an end or a limit set here is known to be left out, and what it has now goes", () => {
  const recurring = { ...standup, expiresAt: null, maxRuns: null } as SendMessageSchedule;
  const once = { ...recurring, trigger: { at: new Date(now + 60 * MINUTE).toISOString() } } as SendMessageSchedule;
  const form = { ...messageOf(recurring), message: "Something else.", maxRuns: "3" };
  assert.equal(losesRecurring({ form }, recurring, once), true);
  assert.deepEqual(Object.keys(updateMessageBody(form, recurring, once) ?? {}), ["action"]);
  assert.equal(losesRecurring({ form: { ...form, maxRuns: "" } }, recurring, once), false);
  assert.equal(losesRecurring({ form }, recurring, recurring), false);
});

test("the limit is in bytes, as the device counts them, without the space around", () => {
  assert.equal(isTooLong("a".repeat(MESSAGE_LIMIT)), false);
  assert.equal(isTooLong(`  ${"a".repeat(MESSAGE_LIMIT)}\n`), false);
  assert.equal(isTooLong("a".repeat(MESSAGE_LIMIT + 1)), true);
  assert.equal(isTooLong("é".repeat(MESSAGE_LIMIT / 2 + 1)), true);
});
