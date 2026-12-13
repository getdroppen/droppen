// The recording modal's waveform as shapes (`wave.ts`): the thin scrolling
// bars that the canvas paints each frame. Silence is a dot, never a gap or a
// dashed line; loud and quiet stand apart in height; the bars glide on
// between two 50 ms bars, start at the right edge and stop at the left.
import assert from "node:assert/strict";
import test from "node:test";
import { BAR_GAP, BAR_WIDTH, barHeight, scrolled, scrollingBars } from "../src/features/voice-input/wave.js";

const PITCH = BAR_WIDTH + BAR_GAP;
const ROOM = 56;

test("a bar's height: its level of the room, never less than a dot", () => {
  assert.equal(barHeight(0, ROOM), BAR_WIDTH, "silence is a dot, as tall as it is wide");
  assert.equal(barHeight(-1, ROOM), BAR_WIDTH, "nothing below");
  assert.equal(barHeight(0.01, ROOM), BAR_WIDTH, "a breath is still a dot");
  assert.equal(barHeight(1, ROOM), ROOM);
  assert.equal(barHeight(2, ROOM), ROOM, "nothing above");
  assert.equal(barHeight(0.5, ROOM), ROOM / 2);
});

test("the scrolling bars: the newest at the right edge, each older one a place further left, loud and quiet apart", () => {
  const bars = scrollingBars([0, 0.2, 1], 0, 300, ROOM);
  assert.deepEqual(
    bars.map((bar) => bar.x),
    [300 - BAR_WIDTH / 2, 300 - BAR_WIDTH / 2 - PITCH, 300 - BAR_WIDTH / 2 - 2 * PITCH],
    "newest first, from the right edge",
  );
  assert.deepEqual(
    bars.map((bar) => bar.height),
    [ROOM, 0.2 * ROOM, BAR_WIDTH],
  );
  assert.ok(bars[0]!.height > 4 * bars[1]!.height, "a loud bar towers over a quiet one");
});

test("the scrolling bars glide: a bar's place on over 50 ms, then they wait for the next", () => {
  assert.equal(scrolled(0), 0);
  assert.equal(scrolled(25), PITCH / 2);
  assert.equal(scrolled(50), PITCH);
  assert.equal(scrolled(500), PITCH, "no further than one place without a new bar");
  assert.equal(scrolled(-5), 0);
  const at = (age: number) => scrollingBars([0.5], age, 300, ROOM)[0]!.x;
  assert.ok(at(10) < at(0) && at(40) < at(10), "moving left as time goes");
});

test("the scrolling bars stop at the left edge: no more than fit", () => {
  const many = Array.from({ length: 80 }, () => 0.5);
  const bars = scrollingBars(many, 0, 120, ROOM);
  assert.ok(bars.length <= Math.ceil(120 / PITCH) + 1, `${bars.length} bars in 120px`);
  assert.ok(bars.at(-1)!.x >= -BAR_WIDTH);
  assert.deepEqual(scrollingBars([], 0, 120, ROOM), [], "nothing heard yet: nothing drawn");
});
