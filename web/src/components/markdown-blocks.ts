/**
 * Split streaming Markdown into top-level blocks at blank lines that are safe
 * CommonMark/GFM/LaTeX boundaries, so completed leading blocks stay reference-
 * equal and can be skipped by `React.memo` while only the active tail block
 * re-parses as chunks arrive.
 */

/** Fenced code opener/closer (``` or ~~~), capturing blockquote prefix (including optional space after `>`), leading indent, and fence run. */
const FENCE_RE = /^((?:[ \t]*> ?)*)([ \t]*)(`{3,}|~{3,})/;
/** Standalone `$$` display math delimiter line (only this closes a remark-math flow math block). */
const DOLLAR_MATH_LINE_RE = /^(?:[ \t]*> ?)*[ \t]*\$\$[ \t]*\r?$/;
/**
 * CommonMark §4.6 HTML blocks that may span blank lines:
 * - Type 1: `<pre>`, `<script>`, `<style>`, `<textarea>`
 * - Type 3: processing instructions (`<?` … `?>`)
 * - Type 4: declarations (`<![A-Za-z]` … `>`, e.g. `<!DOCTYPE`)
 * - Type 5: CDATA (`<![CDATA[` … `]]>`)
 */
const HTML_MULTILINE_OPEN_RE = /^(?:[ \t]*> ?)*[ \t]*(?:<(?:pre|script|style|textarea)(?:[\s>]|$)|<\?|<!(?:[A-Za-z]|\[CDATA\[))/i;
/** Top-level list item start (unordered or ordered). */
const LIST_ITEM_RE = /^ {0,3}(?:[-+*]|\d{1,9}[.)])(?:[ \t]|$)/;
/** Top-level blockquote start. */
const BLOCKQUOTE_RE = /^ {0,3}>/;
/** Indented continuation line (nested list content or indented code block). */
const INDENTED_RE = /^(?: {2,}|\t)/;
/** Blank line. */
const BLANK_RE = /^[ \t]*\r?$/;
/**
 * Reference link or GFM footnote definition — may appear at top level, inside
 * blockquotes/lists, or contain escaped `]` in the label, and may be referenced
 * from any other block. Conservative over-matching is always safe (it only
 * falls back to single-pass rendering).
 */
const REF_DEF_RE = /^(?:[ \t]*(?:>|[-+*]|\d{1,9}[.)]))*[ \t]*\[(?:\\.|[^\]\\])+\]:/m;

/** Strip inline backtick code spans so delimiters like `` `$$` `` do not toggle math state. */
function stripInlineCode(line: string): string {
  return line.replace(/(`+)[^`]*?\1/g, "");
}

/** Count unescaped `$$` tokens on a line (outside inline code spans). */
function countUnescapedDoubleDollar(line: string): number {
  const s = stripInlineCode(line);
  let count = 0;
  for (let i = 0; i < s.length - 1; i++) {
    if (s[i] === "\\") {
      i++;
      continue;
    }
    if (s[i] === "$" && s[i + 1] === "$") {
      count++;
      i++;
    }
  }
  return count;
}

/** Whether a line has an unescaped `token` (`\[` or `\]`) outside inline code spans. */
function hasUnescapedBracketMath(line: string, open: boolean): boolean {
  const s = stripInlineCode(line);
  const target = open ? "[" : "]";
  for (let i = 0; i < s.length - 1; i++) {
    if (s[i] === "\\") {
      if (s[i + 1] === target) return true;
      i++;
    }
  }
  return false;
}

/** Column width of leading spaces/tabs (CommonMark: tab advances to next multiple of 4). */
function indentWidth(ws: string): number {
  let cols = 0;
  for (let i = 0; i < ws.length; i++) {
    cols = ws.charCodeAt(i) === 9 ? cols + (4 - (cols % 4)) : cols + 1;
  }
  return cols;
}

/** Count `>` blockquote markers in a line prefix. */
function quoteDepth(prefix: string): number {
  let count = 0;
  for (let i = 0; i < prefix.length; i++) {
    if (prefix.charCodeAt(i) === 62) count++;
  }
  return count;
}

export function splitMarkdownBlocks(text: string): string[] {
  if (!text || !text.includes("\n")) return [text];
  // Reference-style links and footnotes can span arbitrary blocks; keep as one
  // document so cross-block resolution stays 100% faithful.
  if (REF_DEF_RE.test(text)) return [text];

  const lines = text.split("\n");
  const blocks: string[] = [];
  let blockStart = 0;
  let hasContent = false;
  let hasList = false;
  let hasQuote = false;

  let fenceChar: string | null = null;
  let fenceLen = 0;
  let fenceMaxCloseIndent = 3;
  let fenceQuotes = 0;
  let inDollarMath = false;
  let inBracketMath = false;
  let inHtmlComment = false;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;

    // 1. Fenced code block tracking (highest precedence — nothing inside a fence closes math/HTML or splits).
    // CommonMark §4.5: a closing fence may be indented 0–3 spaces relative to its
    // enclosing container. Top-level / blockquote containers have indent 0 (max 3);
    // inside a list, conservatively cap at max(3, openingIndent) so indented lines
    // never close the fence early (extra merging is always parity-safe).
    if (fenceChar !== null) {
      const m = FENCE_RE.exec(line);
      if (
        m &&
        m[3]![0] === fenceChar &&
        m[3]!.length >= fenceLen &&
        quoteDepth(m[1]!) === fenceQuotes &&
        indentWidth(m[2]!) <= fenceMaxCloseIndent &&
        line.slice(m[0].length).trim() === ""
      ) {
        fenceChar = null;
        fenceLen = 0;
        fenceMaxCloseIndent = 3;
        fenceQuotes = 0;
      }
      continue;
    }

    // 2. Display math block tracking (`$$` — standalone or same-line — and `\[ ... \]`).
    // remark-math flow math blocks only close on a standalone `$$` line, so keep
    // `inDollarMath` active until `DOLLAR_MATH_LINE_RE` matches.
    if (inDollarMath) {
      if (DOLLAR_MATH_LINE_RE.test(line)) inDollarMath = false;
      continue;
    }
    if (inBracketMath) {
      if (hasUnescapedBracketMath(line, false)) inBracketMath = false;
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
        (hasList && LIST_ITEM_RE.test(nextLine)) ||
        (hasQuote && BLOCKQUOTE_RE.test(nextLine));

      if (keepTogether) {
        i = nextIdx - 1;
        continue;
      }

      blocks.push(lines.slice(blockStart, i).join("\n"));
      blockStart = nextIdx;
      hasContent = false;
      hasList = false;
      hasQuote = false;
      i = nextIdx - 1;
      continue;
    }

    // 5. Non-blank line outside protected blocks: track list/quote presence across the whole block
    // (not just its first line) so headings/paragraphs immediately followed by a loose list stay intact.
    hasContent = true;
    if (LIST_ITEM_RE.test(line)) hasList = true;
    if (BLOCKQUOTE_RE.test(line)) hasQuote = true;

    const fenceMatch = FENCE_RE.exec(line);
    if (fenceMatch) {
      const ch = fenceMatch[3]![0]!;
      const rest = line.slice(fenceMatch[0].length);
      const openIndent = indentWidth(fenceMatch[2]!);
      // CommonMark §4.5: backtick fence info string cannot contain backticks,
      // and top-level opening fences may be indented at most 3 spaces.
      if (!(ch === "`" && rest.includes("`")) && (hasList || openIndent <= 3)) {
        fenceChar = ch;
        fenceLen = fenceMatch[3]!.length;
        fenceMaxCloseIndent = hasList ? Math.max(3, openIndent) : 3;
        fenceQuotes = quoteDepth(fenceMatch[1]!);
        continue;
      }
    }

    if (countUnescapedDoubleDollar(line) % 2 === 1) {
      inDollarMath = true;
      continue;
    }
    if (hasUnescapedBracketMath(line, true) && !hasUnescapedBracketMath(line, false)) {
      inBracketMath = true;
      continue;
    }
    const commentStart = line.indexOf("<!--");
    if (commentStart >= 0 && line.indexOf("-->", commentStart + 4) < 0) {
      inHtmlComment = true;
      continue;
    }
    // CommonMark §4.6 multi-line HTML blocks (Types 1, 3, 4, 5) outside code
    // fences may span blank lines and emit raw text nodes adjacent to following
    // blocks; fall back to single-pass rendering for exact DOM parity.
    if (HTML_MULTILINE_OPEN_RE.test(line)) {
      return [text];
    }
  }

  blocks.push(lines.slice(blockStart).join("\n"));
  return blocks;
}
