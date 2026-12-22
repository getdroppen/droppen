/*
 * A session's inputs — every message the person typed into it, and every
 * message another session sent it — worked out in the page exactly as the
 * server works them out for `GET …/inputs` (`crates/droppen-drive/src/inputs.rs`).
 *
 * The server's answer covers the whole transcript; this covers what the page
 * holds: the window, when a server has no such route (an older one, an older
 * agent behind the cloud bridge) or cannot be asked (an offline copy without
 * it), and the items a live session wrote since the answer. The offline copy
 * answers the route itself with `answerInputs` (`offline-inputs.ts`).
 *
 * Whose a user text is, is read with the transcript's own tests
 * (`cross-session.ts`): Droppen's status receipts and `[Droppen]` notices are
 * no input, any other cross-session envelope is a peer's, the rest is the
 * person's. `inputs/corpus.json` beside the Rust module holds the cases both
 * sides are tested against (`web/test/input-index.test.ts`).
 *
 * Nothing here touches the DOM or the network.
 */
import type { components } from "@/api/schema";
import { crossSessionOf, droppenNoticeOf, receiptEventOf } from "./cross-session";

export type InputOrigin = components["schemas"]["InputOrigin"];
export type InputCounts = components["schemas"]["InputCounts"];
export type SessionInput = components["schemas"]["SessionInput"];
export type SessionInputs = components["schemas"]["SessionInputs"];

/** What an input is made of: the fields of a transcript item this reads. */
export interface InputItem {
  role: string;
  kind: string;
  text: string;
  timestamp: string | null;
  images?: readonly unknown[] | null;
  files?: readonly unknown[] | null;
}

/** The server's bounds (`inputs.rs`), the same numbers. */
export const DEFAULT_LIMIT = 300;
export const MAX_LIMIT = 1000;
export const MAX_BYTES = 256 * 1024;
export const PREVIEW_CHARS = 140;
export const PREVIEW_LINES = 4;
export const NAME_CHARS = 80;
export const VALUE_CHARS = 200;

/** The origin of `item`, or `null` when it is no input at all (`origin_of`). */
export function inputOriginOf(item: Pick<InputItem, "role" | "kind" | "text">): InputOrigin | null {
  if (item.role !== "user" || item.kind !== "text" || droppenNoticeOf(item.text) !== null) return null;
  if (receiptEventOf(item.text) !== null) return null;
  return crossSessionOf(item.text) ? "peer" : "person";
}

/** A text cut down for a preview (`Clipped`). */
export interface Clipped {
  text: string;
  more: boolean;
}

/** Whether Unicode code point `cp` matches JavaScript's `\s` character class. */
function isJsWhitespace(cp: number): boolean {
  if (cp <= 0x20) return cp === 0x20 || (cp >= 0x09 && cp <= 0x0d);
  if (cp < 0x80) return false;
  return (
    cp === 0x00a0 ||
    cp === 0x1680 ||
    (cp >= 0x2000 && cp <= 0x200a) ||
    cp === 0x2028 ||
    cp === 0x2029 ||
    cp === 0x202f ||
    cp === 0x205f ||
    cp === 0x3000 ||
    cp === 0xfeff
  );
}

/**
 * `text` cut to `lines` non-blank lines (split on `\n`, each with its
 * whitespace runs collapsed to one space and trimmed) and `chars` characters
 * (code points): past that, `chars - 1` of them, trailing whitespace taken
 * off, then `…`. Whitespace is JavaScript's `\s`, which the server matches.
 */
export function clip(text: string, lines: number, chars: number): Clipped {
  const shown: string[] = [];
  let kept = 0;
  let more = false;
  let lineHasWord = false;
  let pendingSpace = false;

  for (let i = 0; i < text.length; ) {
    const cp = text.codePointAt(i)!;
    const step = cp > 0xffff ? 2 : 1;

    if (cp === 0x0a) {
      lineHasWord = false;
      pendingSpace = false;
      i += 1;
      continue;
    }
    if (isJsWhitespace(cp)) {
      if (lineHasWord) pendingSpace = true;
      i += 1;
      continue;
    }

    if (!lineHasWord) {
      if (kept === lines) {
        more = true;
        break;
      }
      if (kept > 0) {
        if (shown.length >= chars) {
          shown.push("\n");
          break;
        }
        shown.push("\n");
      }
      kept += 1;
      lineHasWord = true;
    } else if (pendingSpace) {
      pendingSpace = false;
      if (shown.length >= chars) {
        shown.push(" ");
        break;
      }
      shown.push(" ");
    }

    // One past the limit is enough to know it is cut.
    if (shown.length >= chars) {
      shown.push(text.slice(i, i + step));
      break;
    }
    shown.push(text.slice(i, i + step));
    i += step;
  }

  if (shown.length > chars) {
    shown.length = Math.max(0, chars - 1);
    while (shown.length > 0 && (shown[shown.length - 1] === " " || shown[shown.length - 1] === "\n")) shown.pop();
    shown.push("…");
    more = true;
  }
  return { text: shown.join(""), more };
}

/** `value`, when it is short enough to be what it says it is. */
function bounded(value: string | null | undefined): string | null {
  if (value == null) return null;
  if (value.length <= VALUE_CHARS) return value;
  if (value.length > VALUE_CHARS * 2) return null;
  let count = 0;
  for (let i = 0; i < value.length; ) {
    const cp = value.codePointAt(i)!;
    count += 1;
    if (count > VALUE_CHARS) return null;
    i += cp > 0xffff ? 2 : 1;
  }
  return value;
}

interface CachedPreview {
  /** Source text at cache time; written and read only by `previewOf` to guard against mutated items. */
  text: string;
  /** Classified origin at cache time; written and read only by `previewOf`. */
  origin: InputOrigin;
  /** Clipped preview for `text`; written by `previewOf`, read by `inputOf`. */
  clipped: Clipped;
  /** Clipped peer sender name (empty when absent); written by `previewOf`, read by `inputOf`. */
  fromName: string;
  /** Bounded peer sender ref (`null` when absent or too long); written by `previewOf`, read by `inputOf`. */
  fromRef: string | null;
}

/** Per-item clipped preview cache: written and read only by `previewOf`. */
const previewCache = new WeakMap<InputItem, CachedPreview>();

function previewOf(part: InputItem, origin: InputOrigin): CachedPreview {
  const hit = previewCache.get(part);
  if (hit && hit.text === part.text && hit.origin === origin) return hit;
  const envelope = origin === "peer" ? crossSessionOf(part.text) : null;
  const said = envelope ? envelope.body : part.text;
  const clipped = clip(said, PREVIEW_LINES, PREVIEW_CHARS);
  // `crossSessionOf` trims the name; one line of it, cut, is what the server sends.
  const fromName = envelope?.from ? clip(envelope.from, 1, NAME_CHARS).text : "";
  const fromRef = bounded(envelope?.ref);
  const entry: CachedPreview = { text: part.text, origin, clipped, fromName, fromRef };
  previewCache.set(part, entry);
  return entry;
}

/** One input: the adjacent items `[first, last]` (absolute indices) it was written as. */
export interface InputRun {
  origin: InputOrigin;
  first: number;
  last: number;
}

/**
 * Every input of `items`, oldest first, numbered from `startIndex`: the
 * person's adjacent items with one timestamp are one input, a peer's never
 * merge (`InputIndex::of`).
 */
export function inputRunsOf(items: readonly InputItem[], startIndex = 0): InputRun[] {
  const runs: InputRun[] = [];
  for (let i = 0; i < items.length; i++) {
    const origin = inputOriginOf(items[i]!);
    if (origin === null) continue;
    const run = runs[runs.length - 1];
    const index = startIndex + i;
    if (run && origin === "person" && run.origin === "person" && run.last + 1 === index) {
      const last = items[run.last - startIndex]!.timestamp;
      if (last != null && items[i]!.timestamp === last) {
        run.last = index;
        continue;
      }
    }
    runs.push({ origin, first: index, last: index });
  }
  return runs;
}

/** How many runs of each origin `runs` holds. */
export function countsOf(runs: readonly InputRun[]): InputCounts {
  let person = 0;
  for (const run of runs) if (run.origin === "person") person += 1;
  return { person, peer: runs.length - person };
}

/** The input `run` is, as the route lists it (`Run::input`); `items` start at `startIndex`. */
export function inputOf(items: readonly InputItem[], run: InputRun, startIndex = 0): SessionInput {
  const firstIndex = run.first - startIndex;
  const lastIndex = run.last - startIndex;
  const first = items[firstIndex]!;
  let shown: Clipped | null = null;
  let speaking = 0;
  let images = 0;
  let files = 0;
  let firstPreview: CachedPreview | null = null;
  for (let i = firstIndex; i <= lastIndex; i++) {
    const part = items[i]!;
    images += part.images?.length ?? 0;
    files += part.files?.length ?? 0;
    const preview = previewOf(part, run.origin);
    if (i === firstIndex) firstPreview = preview;
    const clipped = preview.clipped;
    if (clipped.text === "") continue;
    speaking += 1;
    if (shown === null || (shown.text.startsWith("<") && !clipped.text.startsWith("<"))) shown = clipped;
  }
  const input: SessionInput = {
    index: run.first,
    at: bounded(first.timestamp),
    preview: shown?.text ?? "",
    more: (shown?.more ?? false) || speaking > 1,
    images,
    files,
  };
  if (firstPreview?.fromName) input.fromName = firstPreview.fromName;
  if (firstPreview && firstPreview.fromRef !== null) input.fromRef = firstPreview.fromRef;
  return input;
}

/** What a client asks of a session's inputs (`InputsRequest`). */
export interface InputsRequest {
  origin?: InputOrigin | null;
  before?: number | null;
  limit?: number | null;
}

function jsonBytes(value: unknown): number {
  return new TextEncoder().encode(JSON.stringify(value)).length;
}

/**
 * The route's answer over `items`, numbered from `startIndex`: counts of both
 * origins, and the newest inputs of one before `before`, at most `limit` of
 * them and under `MAX_BYTES` (`SessionInputs::answer`). For an offline copy
 * and the preview's mock server, which answer the route the machine answers.
 */
export function answerInputs(
  items: readonly InputItem[],
  startIndex: number,
  sig: string,
  totalItems: number,
  request: InputsRequest = {},
): SessionInputs {
  const runs = inputRunsOf(items, startIndex);
  const counts = countsOf(runs);
  const origin = request.origin ?? (counts.person > 0 ? "person" : "peer");
  const limit = Math.min(request.limit ?? DEFAULT_LIMIT, MAX_LIMIT);
  const before = request.before ?? Number.MAX_SAFE_INTEGER;
  const answer: SessionInputs = { sig, totalItems, counts, origin, truncated: false, inputs: [] };
  const budget = MAX_BYTES - jsonBytes(answer);
  const page: SessionInput[] = [];
  let bytes = 0;
  for (let i = runs.length - 1; i >= 0; i--) {
    const run = runs[i]!;
    if (run.origin !== origin || run.first >= before) continue;
    if (page.length >= limit) {
      answer.truncated = true;
      break;
    }
    const input = inputOf(items, run, startIndex);
    const next = jsonBytes(input) + (page.length > 0 ? 1 : 0);
    if (page.length > 0 && bytes + next > budget) {
      answer.truncated = true;
      break;
    }
    bytes += next;
    page.push(input);
  }
  answer.inputs = page.reverse();
  return answer;
}

// ------------------------------------------------------------ the list shown

/** The inputs of one origin as the rail and the list show them. */
export interface InputList {
  origin: InputOrigin;
  /** Ascending by `index`: the newest of the session's inputs of this origin, contiguous. */
  inputs: SessionInput[];
  /** How many inputs of this origin there are in all: `inputs` are the last of them. */
  total: number;
  /** Inputs of this origin come before the first of `inputs`, not loaded yet. */
  truncated: boolean;
  /** Only the page's window was read: the server could not be asked. */
  windowOnly: boolean;
}

/** One origin's answer from the server, and how far into the transcript it reached. */
export interface InputPage {
  inputs: SessionInput[];
  /** How many inputs of this origin there were when it was asked. */
  count: number;
  truncated: boolean;
  /** `totalItems` of the transcript it was read from. */
  upTo: number;
}

/** The window the page holds, as the list reads it. */
export interface HeldWindow {
  items: readonly InputItem[];
  startIndex: number;
}

/**
 * The inputs the window holds from `from` on, of `origin`: what a live session
 * wrote after the server answered. A run that began before `from` is the
 * server's already, so only runs starting at `from` or later count.
 */
export function windowInputs(
  held: HeldWindow,
  origin: InputOrigin,
  from = 0,
  runs: readonly InputRun[] = inputRunsOf(held.items, held.startIndex),
): SessionInput[] {
  const out: SessionInput[] = [];
  for (const run of runs) {
    if (run.origin === origin && run.first >= from) out.push(inputOf(held.items, run, held.startIndex));
  }
  return out;
}

/** The server's page of `origin` with the window's newer inputs after it. */
export function listWith(
  origin: InputOrigin,
  page: InputPage,
  held: HeldWindow | null,
  runs?: readonly InputRun[],
): InputList {
  const tail = held ? windowInputs(held, origin, page.upTo, runs) : [];
  return {
    origin,
    inputs: tail.length === 0 ? page.inputs : [...page.inputs, ...tail],
    total: page.count + tail.length,
    truncated: page.truncated,
    windowOnly: false,
  };
}

/** The window's own inputs of `origin`: all there is without the server. */
export function windowList(origin: InputOrigin, held: HeldWindow | null, runs?: readonly InputRun[]): InputList {
  const inputs = held ? windowInputs(held, origin, 0, runs) : [];
  return { origin, inputs, total: inputs.length, truncated: false, windowOnly: true };
}

/**
 * Which origin to show before the reader picks one: the person's while there
 * are enough of them to show, otherwise another session's when those are (a
 * session driven by other sessions, which is most of them), otherwise the
 * person's.
 */
export function autoOrigin(counts: InputCounts): InputOrigin {
  if (counts.person >= MIN_SHOWN) return "person";
  return counts.peer >= MIN_SHOWN ? "peer" : "person";
}

/** The fewest inputs worth a rail or a list: one alone goes nowhere. */
export const MIN_SHOWN = 2;

/** Whether the reader may switch origins: both have enough to show. */
export function canSwitch(counts: InputCounts): boolean {
  return counts.person >= MIN_SHOWN && counts.peer >= MIN_SHOWN;
}

/** The 1-based number of `inputs[at]` among all `total` of its origin. */
export function ordinalOf(list: Pick<InputList, "inputs" | "total">, at: number): number {
  return list.total - (list.inputs.length - at) + 1;
}

/**
 * The position in `inputs` of the last input at or before item `index`, or
 * -1 when every input comes after it. Binary search: the list is ascending.
 */
export function positionAt(inputs: readonly Pick<SessionInput, "index">[], index: number): number {
  let lo = 0;
  let hi = inputs.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (inputs[mid]!.index <= index) lo = mid + 1;
    else hi = mid;
  }
  return lo - 1;
}

// ------------------------------------------------------------- the rail

/** The least distance between two dots, and the most. */
export const DOT_GAP_MIN = 10;
export const DOT_GAP_MAX = 18;
/** The distance between dots once there are too many for the rail's height. */
export const DOT_GAP_WINDOWED = 12;
/** Height of the rail's list button. */
export const RAIL_CAP = 16;
/**
 * Height an end of the rail keeps for its `▲ +N` / `▼ +N`. The caret and the
 * count on one line under it take about 30px; the rest is the room the dots
 * have always been given, so they are spaced as before.
 */
export const RAIL_END = 74;

/**
 * What a cap says for the `n` inputs past its end, short enough for one line:
 * `+N` under a thousand, whole thousands under a million, whole millions from
 * there, each rounded down so it never says more than there are (`+1K` for
 * 1,049, `+999K` for 999,999, `+1M` for 1,999,999). The exact number is in the
 * cap's title and label.
 */
export function capCount(n: number): string {
  if (n < 1000) return `+${n}`;
  if (n < 1_000_000) return `+${Math.floor(n / 1000)}K`;
  return `+${Math.floor(n / 1_000_000)}M`;
}

/** Which of a rail's dots are drawn, and how far apart. */
export interface RailLayout {
  /** The first and one past the last position drawn. */
  start: number;
  end: number;
  /** Positions above the first drawn and below the last. */
  above: number;
  below: number;
  gap: number;
}

/**
 * The dots a rail `height` pixels tall draws of `count`, centred on position
 * `focus`, with `earlier` inputs before them not loaded yet. All of them while
 * each can have `DOT_GAP_MIN` (and the top keeps room for its cap when there
 * are earlier ones); otherwise a window of them `DOT_GAP_WINDOWED` apart, with
 * room for a cap at either end.
 */
export function railLayout(count: number, height: number, focus: number, earlier = 0): RailLayout {
  if (count <= 0) return { start: 0, end: 0, above: 0, below: 0, gap: DOT_GAP_MAX };
  const room = height - (earlier > 0 ? RAIL_END : 0);
  if (count * DOT_GAP_MIN <= room) {
    const gap = Math.max(DOT_GAP_MIN, Math.min(DOT_GAP_MAX, Math.floor(room / count)));
    return { start: 0, end: count, above: 0, below: 0, gap };
  }
  const shown = Math.max(1, Math.min(count, Math.floor((height - 2 * RAIL_END) / DOT_GAP_WINDOWED)));
  const centre = Math.max(0, Math.min(count - 1, focus));
  const start = Math.max(0, Math.min(count - shown, centre - Math.floor(shown / 2)));
  const end = start + shown;
  return { start, end, above: start, below: count - end, gap: DOT_GAP_WINDOWED };
}
