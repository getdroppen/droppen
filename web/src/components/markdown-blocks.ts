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

interface ScanCheckpoint {
  completedBlocks: string[];
  blockStartOffset: number;
  scannedOffset: number;
  hasContent: boolean;
  hasList: boolean;
  hasQuote: boolean;
  fenceChar: string | null;
  fenceLen: number;
  fenceMaxCloseIndent: number;
  fenceQuotes: number;
  inDollarMath: boolean;
  inBracketMath: boolean;
  inHtmlComment: boolean;
  singleBlockFallback: boolean;
}

function emptyCheckpoint(): ScanCheckpoint {
  return {
    completedBlocks: [],
    blockStartOffset: 0,
    scannedOffset: 0,
    hasContent: false,
    hasList: false,
    hasQuote: false,
    fenceChar: null,
    fenceLen: 0,
    fenceMaxCloseIndent: 3,
    fenceQuotes: 0,
    inDollarMath: false,
    inBracketMath: false,
    inHtmlComment: false,
    singleBlockFallback: false,
  };
}

/**
 * Scan lines starting at `cp.scannedOffset` through `text.length`.
 *
 * Complete `\n`-terminated lines (outside trailing blank runs or unclosed
 * blank-line lookaheads) advance `cp` in place so subsequent streaming appends
 * resume right after the last complete line instead of rescanning from byte 0.
 * An incomplete final line or trailing blank-line lookahead is evaluated
 * transiently without mutating `cp`.
 */
function scanIncremental(text: string, cp: ScanCheckpoint): string[] {
  if (!text || !text.includes("\n")) return [text];
  if (cp.singleBlockFallback) return [text];

  // Reference-style links and footnotes can span arbitrary blocks; only the
  // newly appended suffix needs checking because `scannedOffset` is always on a
  // line boundary.
  const unchecked = cp.scannedOffset === 0 ? text : text.slice(cp.scannedOffset);
  if (REF_DEF_RE.test(unchecked)) {
    cp.singleBlockFallback = true;
    return [text];
  }

  let blockStartOffset = cp.blockStartOffset;
  let hasContent = cp.hasContent;
  let hasList = cp.hasList;
  let hasQuote = cp.hasQuote;
  let fenceChar = cp.fenceChar;
  let fenceLen = cp.fenceLen;
  let fenceMaxCloseIndent = cp.fenceMaxCloseIndent;
  let fenceQuotes = cp.fenceQuotes;
  let inDollarMath = cp.inDollarMath;
  let inBracketMath = cp.inBracketMath;
  let inHtmlComment = cp.inHtmlComment;

  let extraBlocks: string[] | null = null;
  let canCommit = true;

  const commitCheckpoint = (nextOffset: number) => {
    cp.blockStartOffset = blockStartOffset;
    cp.scannedOffset = nextOffset;
    cp.hasContent = hasContent;
    cp.hasList = hasList;
    cp.hasQuote = hasQuote;
    cp.fenceChar = fenceChar;
    cp.fenceLen = fenceLen;
    cp.fenceMaxCloseIndent = fenceMaxCloseIndent;
    cp.fenceQuotes = fenceQuotes;
    cp.inDollarMath = inDollarMath;
    cp.inBracketMath = inBracketMath;
    cp.inHtmlComment = inHtmlComment;
  };

  let pos = cp.scannedOffset;
  while (pos < text.length) {
    const nl = text.indexOf("\n", pos);
    const hasNewline = nl >= 0;
    const lineEnd = hasNewline ? nl : text.length;
    const nextPos = hasNewline ? nl + 1 : text.length;
    const line = text.slice(pos, lineEnd);

    if (!hasNewline) canCommit = false;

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
      pos = nextPos;
      if (canCommit) commitCheckpoint(pos);
      continue;
    }

    // 2. Display math block tracking (`$$` — standalone or same-line — and `\[ ... \]`).
    // remark-math flow math blocks only close on a standalone `$$` line, so keep
    // `inDollarMath` active until `DOLLAR_MATH_LINE_RE` matches.
    if (inDollarMath) {
      if (DOLLAR_MATH_LINE_RE.test(line)) inDollarMath = false;
      pos = nextPos;
      if (canCommit) commitCheckpoint(pos);
      continue;
    }
    if (inBracketMath) {
      if (hasUnescapedBracketMath(line, false)) inBracketMath = false;
      pos = nextPos;
      if (canCommit) commitCheckpoint(pos);
      continue;
    }

    // 3. Multi-line HTML comment tracking.
    if (inHtmlComment) {
      if (line.includes("-->")) inHtmlComment = false;
      pos = nextPos;
      if (canCommit) commitCheckpoint(pos);
      continue;
    }

    // 4. Blank line: check if it is a safe top-level boundary before the next non-blank line.
    if (BLANK_RE.test(line)) {
      if (!hasContent) {
        pos = nextPos;
        if (canCommit) commitCheckpoint(pos);
        continue;
      }
      // Look ahead past any consecutive blank lines to find the next non-blank line.
      let lookPos = nextPos;
      let nextLine = "";
      let nextLineComplete = false;
      let foundNonBlank = false;
      while (lookPos < text.length) {
        const lookNl = text.indexOf("\n", lookPos);
        const lookEnd = lookNl >= 0 ? lookNl : text.length;
        const candidate = text.slice(lookPos, lookEnd);
        if (!BLANK_RE.test(candidate)) {
          nextLine = candidate;
          nextLineComplete = lookNl >= 0;
          foundNonBlank = true;
          break;
        }
        lookPos = lookNl >= 0 ? lookNl + 1 : text.length;
      }
      if (!foundNonBlank) {
        // Trailing blank line(s) at EOF: keep the checkpoint before the blank run
        // so future chunks re-evaluate the boundary once content follows.
        break;
      }

      // Only commit past this blank boundary once the following non-blank line
      // is newline-terminated (so `keepTogether` cannot flip on later chars).
      if (!nextLineComplete) canCommit = false;

      const keepTogether =
        INDENTED_RE.test(nextLine) ||
        (hasList && LIST_ITEM_RE.test(nextLine)) ||
        (hasQuote && BLOCKQUOTE_RE.test(nextLine));

      if (keepTogether) {
        pos = lookPos;
        continue;
      }

      // `pos` is the start of the first blank line; `pos - 1` is the `\n` ending the previous block.
      const finished = text.slice(blockStartOffset, pos - 1);
      if (canCommit) {
        cp.completedBlocks.push(finished);
      } else {
        extraBlocks ??= [];
        extraBlocks.push(finished);
      }
      blockStartOffset = lookPos;
      hasContent = false;
      hasList = false;
      hasQuote = false;
      pos = lookPos;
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
        pos = nextPos;
        if (canCommit) commitCheckpoint(pos);
        continue;
      }
    }

    if (countUnescapedDoubleDollar(line) % 2 === 1) {
      inDollarMath = true;
      pos = nextPos;
      if (canCommit) commitCheckpoint(pos);
      continue;
    }
    if (hasUnescapedBracketMath(line, true) && !hasUnescapedBracketMath(line, false)) {
      inBracketMath = true;
      pos = nextPos;
      if (canCommit) commitCheckpoint(pos);
      continue;
    }
    const commentStart = line.indexOf("<!--");
    if (commentStart >= 0 && line.indexOf("-->", commentStart + 4) < 0) {
      inHtmlComment = true;
      pos = nextPos;
      if (canCommit) commitCheckpoint(pos);
      continue;
    }
    // CommonMark §4.6 multi-line HTML blocks (Types 1, 3, 4, 5) outside code
    // fences may span blank lines and emit raw text nodes adjacent to following
    // blocks; fall back to single-pass rendering for exact DOM parity.
    if (HTML_MULTILINE_OPEN_RE.test(line)) {
      if (canCommit) cp.singleBlockFallback = true;
      return [text];
    }

    pos = nextPos;
    if (canCommit) commitCheckpoint(pos);
  }

  const tail = text.slice(blockStartOffset);
  if (extraBlocks) {
    return [...cp.completedBlocks, ...extraBlocks, tail];
  }
  return [...cp.completedBlocks, tail];
}

/**
 * Create a stateful streaming block splitter that reuses completed leading
 * blocks and resumes scanning from the last complete line on append-only
 * updates, falling back cleanly to a full scan if the prefix changes.
 */
export function createMarkdownBlockSplitter(): (text: string) => string[] {
  let cp = emptyCheckpoint();
  let lastText = "";
  let lastBlocks: string[] | null = null;
  let scannedPrefix = "";

  return (text: string): string[] => {
    if (lastBlocks !== null && text === lastText) return lastBlocks;
    if (cp.scannedOffset > 0 && !(text.length >= cp.scannedOffset && text.startsWith(scannedPrefix))) {
      cp = emptyCheckpoint();
      scannedPrefix = "";
    }
    const blocks = scanIncremental(text, cp);
    lastText = text;
    lastBlocks = blocks;
    if (cp.scannedOffset !== scannedPrefix.length) {
      scannedPrefix = cp.scannedOffset > 0 ? text.slice(0, cp.scannedOffset) : "";
    }
    return blocks;
  };
}

export function splitMarkdownBlocks(text: string): string[] {
  return scanIncremental(text, emptyCheckpoint());
}
