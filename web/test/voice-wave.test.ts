// The recording modal's waveform as shapes (`wave.ts`): the scrolling bars,
// the envelope and the pulse that the canvas paints each frame. Silence is a
// dot, never a gap or a dashed line; loud and quiet stand apart in height;
// the scrolling looks glide on between two bars and start at the right edge;
// the pulse is mirrored about its centre, tallest in the middle, and eases
// towards its targets.
import assert from "node:assert/strict";
import test from "node:test";
import {
  BAR_GAP,
  BAR_WIDTH,
  barHeight,
  eased,
  envelope,
  PULSE_BARS,
  PULSE_GAP,
  PULSE_WIDTH,
  pulseTargets,
  pulseXs,
  ROUND_OFF,
  scrolled,
  scrollingBars,
} from "../src/features/voice-input/wave.js";

const PITCH = BAR_WIDTH + BAR_GAP;
const ROOM = 56;

test("a bar's height: its level of the room, never less than a dot", () => {
  assert.equal(barHeight(0, ROOM), BAR_WIDTH, "silence is a dot, as tall as it is wide");
  assert.equal(barHeight(-1, ROOM), BAR_WIDTH, "nothing below");
  assert.equal(barHeight(0.01, ROOM), BAR_WIDTH, "a breath is still a dot");
  assert.equal(barHeight(1, ROOM), ROOM);
  assert.equal(barHeight(2, ROOM), ROOM, "nothing above");
  assert.equal(barHeight(0.5, ROOM), ROOM / 2);
  assert.equal(barHeight(0, ROOM, PULSE_WIDTH), PULSE_WIDTH, "a pulse bar's dot is its own width");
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

test("the envelope: from the middle line before the oldest, a point per level, rounded off short of the right edge", () => {
  const points = envelope([0, 0.5, 1], 0, 300, ROOM);
  assert.equal(points.length, 4);
  assert.equal(points[0]!.half, 0, "it starts on the middle line");
  assert.ok(points[0]!.x < points[1]!.x, "left to right");
  assert.equal(points[1]!.half, 0.75, "silence is never thinner than a line");
  assert.equal(points[2]!.half, ROOM / 4);
  assert.equal(points[3]!.half, ROOM / 2, "the newest, loud: the whole room");
  assert.equal(points[3]!.x, 300 - ROUND_OFF - BAR_WIDTH / 2, "room left to round it off");
  assert.deepEqual(envelope([], 0, 300, ROOM), []);
});

test("the pulse: centred, mirrored about its centre, tallest in the middle", () => {
  const xs = pulseXs(400);
  assert.equal(xs.length, PULSE_BARS);
  const span = PULSE_BARS * PULSE_WIDTH + (PULSE_BARS - 1) * PULSE_GAP;
  assert.equal(xs[0]! - PULSE_WIDTH / 2, (400 - span) / 2, "as much room on either side");
  const heights = pulseTargets(1, 3.7, ROOM);
  for (let i = 0; i < PULSE_BARS; i++) assert.equal(heights[i], heights[PULSE_BARS - 1 - i], `bar ${i} mirrors its twin`);
  const middle = heights[(PULSE_BARS - 1) / 2]!;
  assert.ok(middle > heights[0]! * 2, `the middle (${middle}) well above the ends (${heights[0]})`);
  assert.ok(heights.every((height) => height <= ROOM));
});

test("the pulse follows the level: silence is a row of dots, louder is taller, and each bar sways on its own", () => {
  assert.ok(pulseTargets(0, 1, ROOM).every((height) => height === PULSE_WIDTH), "silence: dots");
  const quiet = pulseTargets(0.2, 1, ROOM);
  const loud = pulseTargets(0.9, 1, ROOM);
  assert.ok(loud.every((height, i) => height >= quiet[i]!), "louder is never shorter");
  const now = pulseTargets(0.9, 1, ROOM);
  const later = pulseTargets(0.9, 1.4, ROOM);
  assert.ok(now.some((height, i) => Math.abs(height - later[i]!) > 0.5), "the bars move while the level holds");
});

test("a pulse bar eases towards its target: up quickly, down slowly, never past it", () => {
  assert.equal(eased(10, 10, 16), 10);
  const up = eased(4, 40, 16);
  const down = eased(40, 4, 16);
  assert.ok(up > 4 && up < 40);
  assert.ok(down < 40 && down > 4);
  assert.ok(up - 4 > 40 - down, `rising (${up - 4}) faster than falling (${40 - down})`);
  assert.ok(Math.abs(eased(4, 40, 1_000) - 40) < 0.01, "there after a second");
  assert.equal(eased(4, 40, -16), 4, "no time, no move");
});
