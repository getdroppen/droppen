// Voice input under way marks the tab (`features/voice-input/interrupted.ts`):
// marked while any recording or transcription is, unmarked once the last one
// ends, and taken by the next page of the tab, which says it only when the
// mark is fresh.
import assert from "node:assert/strict";
import test from "node:test";
import {
  holdVoiceUnderWay,
  INTERRUPTED_FRESH_MS,
  INTERRUPTED_KEY,
  takeInterruptedVoice,
} from "../src/features/voice-input/interrupted.js";
import { MemoryStorage } from "./storage.js";

const NOW = Date.parse("2026-12-15T02:00:00Z");

test("marked while any is under way, and unmarked once the last one ends", () => {
  const tab = new MemoryStorage();
  const recording = holdVoiceUnderWay(tab, NOW);
  assert.deepEqual(JSON.parse(tab.getItem(INTERRUPTED_KEY)!), { at: NOW });
  const transcribing = holdVoiceUnderWay(tab, NOW + 1_000);
  recording();
  assert.ok(tab.getItem(INTERRUPTED_KEY) !== null, "one still under way");
  recording();
  assert.ok(tab.getItem(INTERRUPTED_KEY) !== null, "a release counts once");
  transcribing();
  assert.equal(tab.getItem(INTERRUPTED_KEY), null);
});

test("the next page takes a fresh mark and says it; the mark is gone either way", () => {
  const tab = new MemoryStorage({ [INTERRUPTED_KEY]: JSON.stringify({ at: NOW }) });
  assert.equal(takeInterruptedVoice(tab, NOW + 3_000), true);
  assert.equal(tab.getItem(INTERRUPTED_KEY), null);
  assert.equal(takeInterruptedVoice(tab, NOW + 4_000), false, "said once");
});

test("a mark from a page long gone, from the future, or unreadable is taken and not said", () => {
  for (const raw of [JSON.stringify({ at: NOW - INTERRUPTED_FRESH_MS }), JSON.stringify({ at: NOW + 60_000 }), "{", JSON.stringify({ at: "now" }), "null"]) {
    const tab = new MemoryStorage({ [INTERRUPTED_KEY]: raw });
    assert.equal(takeInterruptedVoice(tab, NOW), false, raw);
    assert.equal(tab.getItem(INTERRUPTED_KEY), null, raw);
  }
  assert.equal(takeInterruptedVoice(new MemoryStorage(), NOW), false, "no mark");
  assert.equal(takeInterruptedVoice(null, NOW), false, "no storage");
});

test("a storage that refuses is no failure: a reload then goes unsaid", () => {
  const refusing = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("denied");
    },
    removeItem: () => {
      throw new Error("denied");
    },
  };
  const release = holdVoiceUnderWay(refusing, NOW);
  assert.doesNotThrow(release);
  assert.equal(takeInterruptedVoice(refusing, NOW), false);
});
