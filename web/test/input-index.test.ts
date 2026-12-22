// A session's inputs as the page works them out (`features/sessions/input-index.ts`).
//
// The first half replays the server's corpus (`crates/droppen-drive/src/inputs/corpus.json`,
// which `inputs/tests.rs` reads too) against the port: every item case and
// every transcript, field for field, so the rail drawn from the page's window
// and the one drawn from `GET …/inputs` cannot disagree on whose a message is
// or on what its preview says. The second half is the rest of the logic the
// rail and the list stand on: paging, the window's newer inputs after an
// answer, numbering, the current input, and which dots a rail draws.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  answerInputs,
  autoOrigin,
  canSwitch,
  clip,
  countsOf,
  DOT_GAP_MAX,
  DOT_GAP_MIN,
  DOT_GAP_WINDOWED,
  inputOf,
  inputOriginOf,
  inputRunsOf,
  listWith,
  MAX_BYTES,
  ordinalOf,
  positionAt,
  railLayout,
  RAIL_END,
  windowList,
  type InputItem,
  type InputOrigin,
  type SessionInput,
} from "../src/features/sessions/input-index.js";

/* ── the server's corpus ────────────────────────────────────────────────── */

interface CorpusItem {
  role: string;
  kind: string;
  text: string;
  at?: string;
  images?: number;
  files?: number;
}

interface Expected {
  index?: number;
  at?: string | null;
  origin?: InputOrigin;
  preview: string;
  more: boolean;
  images?: number;
  files?: number;
  fromName?: string;
  fromRef?: string;
}

interface Corpus {
  items: { case: string; item: CorpusItem; input: Expected | null }[];
  transcripts: {
    case: string;
    items: CorpusItem[];
    counts: { person: number; peer: number };
    inputs: { person: Expected[]; peer: Expected[] };
  }[];
}

const corpus = JSON.parse(
  readFileSync(new URL("../../crates/droppen-drive/src/inputs/corpus.json", import.meta.url), "utf8"),
) as Corpus;

/** A corpus item as the wire carries it: attachments as lists. */
function itemOf(c: CorpusItem): InputItem {
  return {
    role: c.role,
    kind: c.kind,
    text: c.text,
    timestamp: c.at ?? null,
    ...(c.images ? { images: Array.from({ length: c.images }, (_, n) => `/uploads/image-${n}.png`) } : {}),
    ...(c.files ? { files: Array.from({ length: c.files }, (_, n) => ({ name: `notes-${n}.txt`, path: `/uploads/notes-${n}.txt` })) } : {}),
  };
}

/** The input the corpus expects, as the route sends it (absent optional fields left out). */
function inputOfExpected(e: Expected): SessionInput {
  return {
    index: e.index ?? 0,
    at: e.at ?? null,
    preview: e.preview,
    more: e.more,
    images: e.images ?? 0,
    files: e.files ?? 0,
    ...(e.fromName !== undefined ? { fromName: e.fromName } : {}),
    ...(e.fromRef !== undefined ? { fromRef: e.fromRef } : {}),
  };
}

test("the corpus is the one the server is tested against: 45 item cases and 6 transcripts", () => {
  assert.equal(corpus.items.length, 45);
  assert.equal(corpus.transcripts.length, 6);
});

test("every item case of the corpus: whose input it is, and the input the route lists", () => {
  const differ: string[] = [];
  for (const { case: name, item, input } of corpus.items) {
    const wire = itemOf(item);
    const origin = inputOriginOf(wire);
    const runs = inputRunsOf([wire]);
    if (input === null) {
      if (origin !== null || runs.length !== 0) differ.push(`${name}: an input (${origin}), the server says none`);
      continue;
    }
    if (origin !== input.origin) differ.push(`${name}: origin ${origin}, the server says ${input.origin}`);
    const got = runs.length === 1 ? inputOf([wire], runs[0]!) : null;
    try {
      assert.deepStrictEqual(got, inputOfExpected(input));
    } catch {
      differ.push(`${name}: ${JSON.stringify(got)} ≠ ${JSON.stringify(inputOfExpected(input))}`);
    }
  }
  assert.deepEqual(differ, []);
});

test("every transcript of the corpus: counts, merging and both origins' lists", () => {
  for (const { case: name, items, counts, inputs } of corpus.transcripts) {
    const wire = items.map(itemOf);
    assert.deepEqual(countsOf(inputRunsOf(wire)), counts, `${name}: counts`);
    for (const origin of ["person", "peer"] as const) {
      const expected = inputs[origin].map(inputOfExpected);
      const answer = answerInputs(wire, 0, "sig-1", wire.length, { origin });
      assert.deepStrictEqual(answer.inputs, expected, `${name}: ${origin} from the route`);
      assert.deepEqual(answer.counts, counts, `${name}: ${origin} counts`);
      assert.equal(answer.truncated, false);
      assert.deepStrictEqual(windowList(origin, { items: wire, startIndex: 0 }).inputs, expected, `${name}: ${origin} from the window`);
    }
  }
});

test("a window that starts past item 0 numbers its inputs from where it starts", () => {
  const { items } = corpus.transcripts[0]!;
  const wire = items.map(itemOf);
  const list = windowList("person", { items: wire, startIndex: 500 });
  assert.deepEqual(list.inputs.map((i) => i.index), [500, 503]);
  assert.equal(list.windowOnly, true);
  assert.equal(list.total, 2);
});

/* ── the clip, beyond the corpus ────────────────────────────────────────── */

test("a preview is cut by code points, never inside a surrogate pair", () => {
  const cut = clip("😀".repeat(200), 4, 140);
  assert.equal(Array.from(cut.text).length, 140);
  assert.ok(cut.text.endsWith("…"));
  assert.ok(!/[\uD800-\uDBFF]…$/.test(cut.text), "no lone high surrogate before the ellipsis");
  assert.deepEqual(clip("  \n \t ", 4, 140), { text: "", more: false });
  assert.deepEqual(clip("a\nb", 1, 140), { text: "a", more: true });
});

test("clip stops once truncation is decided without splitting or converting the whole string", (t) => {
  const longCjk = "中".repeat(50_000);
  const splitSpy = t.mock.method(String.prototype, "split");
  const arrayFromSpy = t.mock.method(Array, "from");

  const cut = clip(longCjk, 4, 140);
  assert.deepEqual(cut, { text: `${"中".repeat(139)}…`, more: true });
  assert.equal(splitSpy.mock.callCount(), 0, "must not split the full prompt into lines or words");
  assert.equal(arrayFromSpy.mock.callCount(), 0, "must not materialize an Array of every code point");
});

test("clip matches reference line-and-whitespace semantics across edge cases", () => {
  const referenceClip = (text: string, lines: number, chars: number) => {
    const shown: string[] = [];
    let kept = 0;
    let more = false;
    outer: for (const line of text.split("\n")) {
      const words = line.split(/\s/).filter((word) => word !== "");
      if (words.length === 0) continue;
      if (kept === lines) {
        more = true;
        break;
      }
      let gap: string | null = kept > 0 ? "\n" : null;
      kept += 1;
      for (const word of words) {
        const said = Array.from(word);
        if (gap !== null) said.unshift(gap);
        for (const c of said) {
          if (shown.length > chars) break outer;
          shown.push(c);
        }
        gap = " ";
      }
    }
    if (shown.length > chars) {
      shown.length = Math.max(0, chars - 1);
      while (shown.length > 0 && (shown[shown.length - 1] === " " || shown[shown.length - 1] === "\n")) shown.pop();
      shown.push("…");
      more = true;
    }
    return { text: shown.join(""), more };
  };

  const samples = [
    "",
    "   \n\t\r\n\u3000\ufeff  ",
    "abc",
    "abc   ",
    "abc\n   \n",
    "abc d",
    "ab c",
    "a bc",
    "abc\nd",
    "abcd\ne",
    "  first\t\tline  \r\n\r\n\u3000second\u00a0line\u2028word\u2029tail\nthird\nfourth\nfifth",
    "line1\rword2\nline2",
    "😀😁😂😃😄",
    "a\uD800b\uDFFFc",
    "一二三四五六七八九十",
  ];
  for (const sample of samples) {
    for (const lines of [0, 1, 2, 4]) {
      for (const chars of [0, 1, 2, 3, 5, 10, 140]) {
        assert.deepEqual(
          clip(sample, lines, chars),
          referenceClip(sample, lines, chars),
          `mismatch for lines=${lines} chars=${chars} sample=${JSON.stringify(sample)}`,
        );
      }
    }
  }
});

test("windowList caches clipped previews by input object across transcript deltas", (t) => {
  const longPrompt = person(`${"中".repeat(30_000)} 结尾`, "t0");
  const longPeer = peer("acp/planner", `${"文".repeat(30_000)} tail`);
  const items: InputItem[] = [longPrompt, reply("r0"), longPeer, reply("r1")];

  const firstPerson = windowList("person", { items, startIndex: 0 });
  const firstPeer = windowList("peer", { items, startIndex: 0 });

  const splitSpy = t.mock.method(String.prototype, "split");
  const arrayFromSpy = t.mock.method(Array, "from");
  const codePointAtSpy = t.mock.method(String.prototype, "codePointAt");

  // New assistant reply arrives: `items` is a new array containing the same InputItem references.
  const grown = [...items, reply("r2")];
  const secondPerson = windowList("person", { items: grown, startIndex: 0 });
  const secondPeer = windowList("peer", { items: grown, startIndex: 0 });

  assert.deepEqual(secondPerson, firstPerson);
  assert.deepEqual(secondPeer, firstPeer);
  assert.equal(splitSpy.mock.callCount(), 0, "cached preview must not re-split");
  assert.equal(arrayFromSpy.mock.callCount(), 0, "cached preview must not re-allocate code-point arrays");
  assert.equal(codePointAtSpy.mock.callCount(), 0, "cached preview must not re-scan code points");
});

/* ── the route's answer over a copy ─────────────────────────────────────── */

const person = (text: string, timestamp: string | null = null): InputItem => ({ role: "user", kind: "text", text, timestamp });
const reply = (text: string): InputItem => ({ role: "assistant", kind: "text", text, timestamp: null });
const peer = (from: string, text: string): InputItem =>
  person(`<cross-session-message from="${from}" from-name="Sender">\n\n${text}\n</cross-session-message>`);

/** `n` prompts, each answered: the prompts at the even indices. */
const conversation = (n: number) => Array.from({ length: n }, (_, i) => [person(`prompt ${i}`), reply(`answer ${i}`)]).flat();
const indices = (inputs: readonly SessionInput[]) => inputs.map((i) => i.index);

test("an answer lists the newest inputs, pages back with before, and says when more came before", () => {
  const items = conversation(10);
  const first = answerInputs(items, 0, "s", items.length, { limit: 3 });
  assert.deepEqual(indices(first.inputs), [14, 16, 18]);
  assert.equal(first.truncated, true);
  assert.equal(first.origin, "person");
  const second = answerInputs(items, 0, "s", items.length, { limit: 3, before: first.inputs[0]!.index });
  assert.deepEqual(indices(second.inputs), [8, 10, 12]);
  const last = answerInputs(items, 0, "s", items.length, { limit: 100, before: 4 });
  assert.deepEqual(indices(last.inputs), [0, 2]);
  assert.equal(last.truncated, false);
});

test("an answer defaults to another session's messages when the person wrote none, and stays under its byte cap", () => {
  const driven = [peer("acp/a", "do it"), reply("ok"), peer("acp/a", "and this")];
  const answer = answerInputs(driven, 0, "s", driven.length);
  assert.equal(answer.origin, "peer");
  assert.deepEqual(answer.counts, { person: 0, peer: 2 });
  // 140 characters of three bytes each: a thousand of them are over the cap.
  const long = Array.from({ length: 1000 }, (_, i) => person(`${"中".repeat(400)} ${i}`));
  const capped = answerInputs(long, 0, "s", long.length, { limit: 1000 });
  assert.ok(capped.truncated);
  assert.ok(new TextEncoder().encode(JSON.stringify(capped)).length <= MAX_BYTES);
  assert.ok(capped.inputs.length > 0 && capped.inputs.length < 1000);
});

/* ── the list shown ─────────────────────────────────────────────────────── */

test("the window's newer inputs follow the server's page, and a message split at its edge is not counted twice", () => {
  const items = conversation(4); // prompts at 0, 2, 4, 6
  const page = { inputs: answerInputs(items, 0, "s", 7).inputs, count: 4, truncated: false, upTo: 7 };
  // The second block of the prompt at 6 came in after the answer (index 7), then a new prompt at 9.
  const grown = [...items.slice(0, 6), person("prompt 3", "t3"), person("more of it", "t3"), reply("a"), person("prompt 4", "t4")];
  const list = listWith("person", page, { items: grown.slice(4), startIndex: 4 });
  assert.deepEqual(indices(list.inputs), [0, 2, 4, 6, 9]);
  assert.equal(list.total, 5);
  assert.equal(list.windowOnly, false);
  assert.equal(ordinalOf(list, 4), 5);
});

test("numbering counts the inputs not loaded yet", () => {
  const list = { inputs: [{ index: 40 }, { index: 50 }, { index: 60 }] as SessionInput[], total: 32 };
  assert.equal(ordinalOf(list, 0), 30);
  assert.equal(ordinalOf(list, 2), 32);
});

test("the current input is the last at or before the item at the top of the view", () => {
  const inputs = [{ index: 3 }, { index: 10 }, { index: 25 }];
  assert.equal(positionAt(inputs, 0), -1);
  assert.equal(positionAt(inputs, 3), 0);
  assert.equal(positionAt(inputs, 9), 0);
  assert.equal(positionAt(inputs, 10), 1);
  assert.equal(positionAt(inputs, 1000), 2);
  assert.equal(positionAt([], 5), -1);
});

test("the person's inputs are shown first; a session other sessions drive shows theirs", () => {
  assert.equal(autoOrigin({ person: 3, peer: 40 }), "person");
  assert.equal(autoOrigin({ person: 0, peer: 40 }), "peer");
  // One message of the person's is nowhere to go: the rail stays the other sessions'.
  assert.equal(autoOrigin({ person: 1, peer: 40 }), "peer");
  assert.equal(autoOrigin({ person: 1, peer: 1 }), "person");
  assert.equal(canSwitch({ person: 2, peer: 2 }), true);
  assert.equal(canSwitch({ person: 5, peer: 1 }), false);
  assert.equal(canSwitch({ person: 0, peer: 9 }), false);
});

/* ── the rail ───────────────────────────────────────────────────────────── */

test("a rail draws every dot while each has room, spaced between the least and the most", () => {
  assert.deepEqual(railLayout(4, 600, 0), { start: 0, end: 4, above: 0, below: 0, gap: DOT_GAP_MAX });
  const tight = railLayout(50, 600, 10);
  assert.equal(tight.end - tight.start, 50);
  assert.equal(tight.gap, 12);
  assert.equal(railLayout(60, 600, 0).gap, DOT_GAP_MIN);
  assert.deepEqual(railLayout(0, 600, 0).end, 0);
  // Earlier inputs not loaded: the top keeps room for their cap.
  assert.deepEqual(railLayout(50, 600, 0, 10), { start: 0, end: 50, above: 0, below: 0, gap: 10 });
  assert.equal(railLayout(59, 600, 0, 10).end - railLayout(59, 600, 0, 10).start, Math.floor((600 - 2 * RAIL_END) / DOT_GAP_WINDOWED));
});

test("past that, a window of dots centred on the current one, with what is above and below it counted", () => {
  const height = 600;
  const shown = Math.floor((height - 2 * RAIL_END) / DOT_GAP_WINDOWED);
  const mid = railLayout(300, height, 150);
  assert.equal(mid.end - mid.start, shown);
  assert.ok(mid.start <= 150 && 150 < mid.end);
  assert.equal(mid.above + (mid.end - mid.start) + mid.below, 300);
  assert.equal(mid.gap, DOT_GAP_WINDOWED);
  const top = railLayout(300, height, 0);
  assert.equal(top.start, 0);
  assert.equal(top.above, 0);
  const bottom = railLayout(300, height, 299);
  assert.equal(bottom.end, 300);
  assert.equal(bottom.below, 0);
  assert.equal(railLayout(300, 10, 5).end - railLayout(300, 10, 5).start, 1, "never less than one dot");
});
