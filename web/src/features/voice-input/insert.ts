/*
 * Where a transcript goes: into the message at the cursor, replacing what is
 * selected, never sent. Words written with spaces get one on each side where
 * the text around has none; Chinese and Japanese, and punctuation, are
 * joined as they are.
 */

/** Scripts written without spaces between words, and their punctuation. */
const UNSPACED = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}　-〿＀-￯]/u;
const OPENING = /[([{"'“‘«]/;
const CLOSING = /[.,;:!?)\]}"'”’»%…]/;

/** Whether a space belongs between `a` and `b`, two characters side by side. */
function spaceBetween(a: string | undefined, b: string | undefined): boolean {
  if (!a || !b || /\s/.test(a) || /\s/.test(b)) return false;
  if (UNSPACED.test(a) || UNSPACED.test(b)) return false;
  return !OPENING.test(a) && !CLOSING.test(b);
}

const lastChar = (s: string): string | undefined => /(.)$/su.exec(s)?.[1];
const firstChar = (s: string): string | undefined => /^(.)/su.exec(s)?.[1];

export interface Insertion {
  /** The message with the transcript in. */
  readonly text: string;
  /** The span replaced: the selection, clamped to the text. */
  readonly start: number;
  readonly end: number;
  /** What replaces it: the transcript, with the spaces it needs. */
  readonly piece: string;
  /** The cursor after it. */
  readonly caret: number;
}

/** `said` put into `text` over the selection `start`..`end`. */
export function insertAt(text: string, start: number, end: number, said: string): Insertion {
  const from = Math.max(0, Math.min(start, end, text.length));
  const to = Math.max(from, Math.min(Math.max(start, end), text.length));
  const before = text.slice(0, from);
  const after = text.slice(to);
  const lead = spaceBetween(lastChar(before), firstChar(said)) ? " " : "";
  const trail = spaceBetween(lastChar(said), firstChar(after)) ? " " : "";
  const piece = `${lead}${said}${trail}`;
  return { text: `${before}${piece}${after}`, start: from, end: to, piece, caret: from + lead.length + said.length };
}

/**
 * Whether a transcript may go into `field` as the browser's own edit (which
 * lands wherever the focus is): the field is on the page, shown and
 * editable, and the focus is in it, on its composer's voice controls (the
 * microphone button, or `modal`, the composer's recording modal), or
 * nowhere. Focus anywhere else, another field in the same composer included
 * (a model id), is never taken.
 */
export function editableHere(field: HTMLTextAreaElement, modal: Element | null = null): boolean {
  if (!field.isConnected || field.disabled || field.readOnly || field.getClientRects().length === 0) return false;
  const focused = field.ownerDocument.activeElement;
  if (focused === null || focused === field || focused === field.ownerDocument.body) return true;
  const controls = focused.closest("[data-voice-state]");
  if (controls === null) return false;
  return (modal?.contains(controls) ?? false) || (field.closest("[data-composer]")?.contains(controls) ?? false);
}
