/**
 * Split streaming Markdown into top-level blocks at blank lines that are safe
 * CommonMark/GFM/LaTeX boundaries, so completed leading blocks stay reference-
 * equal and can be skipped by `React.memo` while only the active tail block
 * re-parses as chunks arrive.
 */

/** Fenced code opener/closer (``` or ~~~), allowing list indent or blockquote prefix. */
const FENCE_RE = /^(?:[ \t]*>)*[ \t]*(`{3,}|~{3,})/;
/** Standalone `$$` display math delimiter line. */
const DOLLAR_MATH_LINE_RE = /^(?:[ \t]*>)*[ \t]*\$\$[ \t]*\r?$/;
/** Standalone `\[` / `\]` display math delimiter lines. */
const BRACKET_MATH_OPEN_RE = /^(?:[ \t]*>)*[ \t]*\\\[[ \t]*\r?$/;
const BRACKET_MATH_CLOSE_RE = /^(?:[ \t]*>)*[ \t]*\\\][ \t]*\r?$/;
/** Top-level list item start (unordered or ordered). */
const LIST_ITEM_RE = /^ {0,3}(?:[-+*]|\d{1,9}[.)])(?:[ \t]|$)/;
/** Top-level blockquote start. */
const BLOCKQUOTE_RE = /^ {0,3}>/;
/** Indented continuation line (nested list content or indented code block). */
const INDENTED_RE = /^(?: {2,}|\t)/;
/** Blank line. */
const BLANK_RE = /^[ \t]*\r?$/;
/** Reference link or GFM footnote definition — may be referenced from any other block. */
const REF_DEF_RE = /^[ \t]{0,3}\[[^\]]+\]:/m;

export function splitMarkdownBlocks(text: string): string[] {
  if (!text || !text.includes("\n")) return [text];
  // Reference-style links and footnotes can span arbitrary blocks; keep as one
  // document so cross-block resolution stays 100% faithful.
  if (REF_DEF_RE.test(text)) return [text];

  const lines = text.split("\n");
  const blocks: string[] = [];
  let blockStart = 0;
  let hasContent = false;
  let blockKind: "other" | "list" | "quote" = "other";

  let fenceChar: string | null = null;
  let fenceLen = 0;
  let inDollarMath = false;
  let inBracketMath = false;
  let inHtmlComment = false;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;

    // 1. Fenced code block tracking (highest precedence — nothing inside a fence closes math/HTML or splits).
    if (fenceChar !== null) {
      const m = FENCE_RE.exec(line);
      if (m && m[1]![0] === fenceChar && m[1]!.length >= fenceLen && line.slice(m[0].length).trim() === "") {
        fenceChar = null;
        fenceLen = 0;
      }
      continue;
    }

    // 2. Display math block tracking (`$$` and `\[ ... \]`).
    if (inDollarMath) {
      if (DOLLAR_MATH_LINE_RE.test(line)) inDollarMath = false;
      continue;
    }
    if (inBracketMath) {
      if (BRACKET_MATH_CLOSE_RE.test(line)) inBracketMath = false;
      continue;
    }

    // 3. Multi-line HTML comment tracking.
    if (inHtmlComment) {
      if (line.includes("-->")) inHtmlComment = false;
      continue;
    }

    // 4. Blank line: check if it is a safe top-level boundary before the next non-blank line.
    if (BLANK_RE.test(line)) {
      if (!hasContent) continue;
      let nextIdx = i + 1;
      while (nextIdx < lines.length && BLANK_RE.test(lines[nextIdx]!)) nextIdx++;
      if (nextIdx >= lines.length) break;

      const nextLine = lines[nextIdx]!;
      const keepTogether =
        INDENTED_RE.test(nextLine) ||
        (blockKind === "list" && LIST_ITEM_RE.test(nextLine)) ||
        (blockKind === "quote" && BLOCKQUOTE_RE.test(nextLine));

      if (keepTogether) {
        i = nextIdx - 1;
        continue;
      }

      blocks.push(lines.slice(blockStart, i).join("\n"));
      blockStart = nextIdx;
      hasContent = false;
      blockKind = "other";
      i = nextIdx - 1;
      continue;
    }

    // 5. Non-blank line outside protected blocks: classify block start and check openers.
    if (!hasContent) {
      hasContent = true;
      if (LIST_ITEM_RE.test(line)) blockKind = "list";
      else if (BLOCKQUOTE_RE.test(line)) blockKind = "quote";
      else blockKind = "other";
    }

    const fenceMatch = FENCE_RE.exec(line);
    if (fenceMatch) {
      const ch = fenceMatch[1]![0]!;
      const rest = line.slice(fenceMatch[0].length);
      // CommonMark: backtick fence info string cannot contain backticks.
      if (!(ch === "`" && rest.includes("`"))) {
        fenceChar = ch;
        fenceLen = fenceMatch[1]!.length;
        continue;
      }
    }

    if (DOLLAR_MATH_LINE_RE.test(line)) {
      inDollarMath = true;
      continue;
    }
    if (BRACKET_MATH_OPEN_RE.test(line)) {
      inBracketMath = true;
      continue;
    }
    const commentStart = line.indexOf("<!--");
    if (commentStart >= 0 && line.indexOf("-->", commentStart + 4) < 0) {
      inHtmlComment = true;
    }
  }

  blocks.push(lines.slice(blockStart).join("\n"));
  return blocks;
}
