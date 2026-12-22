import { CheckIcon, CopyIcon } from "@phosphor-icons/react";
import { createContext, memo, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import ReactMarkdown, { defaultUrlTransform } from "react-markdown";
import { DownloadLink } from "@/components/host-file";
import { LightboxImage } from "@/components/image-lightbox";
import { createMarkdownBlockSplitter } from "@/components/markdown-blocks";
import { gfm } from "@/components/markdown-gfm";
import { MermaidBlock } from "@/components/mermaid-block";
import { ImageFallback } from "@/components/source-image";
import { useCopy } from "@/lib/clipboard";
import { cn } from "@/lib/cn";
import { localFilePath } from "@/lib/fs-url";
import { imageSource } from "@/lib/image-source";

/** A link the agent wrote to a file on the host, turned into a real download. */
function FileLink({ path, children }: { path: string; children: React.ReactNode }) {
  return (
    <DownloadLink
      path={path}
      name={path.split("/").pop() || undefined}
      title={path}
      className="text-fg underline decoration-border-strong underline-offset-[3px] hover:decoration-fg"
    >
      {children}
    </DownloadLink>
  );
}

/**
 * Whether an image is the content of a link (`[![badge](…)](…)`), where a
 * thumbnail button would fight the link for the click and a card's own
 * anchor or button would be nested inside it.
 */
const InLink = createContext(false);

/**
 * A picture the agent put in its reply: a bounded thumbnail that opens full
 * size, from the host, through the GitHub proxy or straight from the web once
 * the reader asks for it — see `lib/image-source.ts` for which. Only `![]()`
 * gets here; a plain link to an image file stays a link.
 */
function MarkdownImage({ src, alt }: { src?: string; alt: string }) {
  const inLink = useContext(InLink);
  const source = imageSource(src);
  if (!source) return <ImageFallback alt={alt} reason={src || null} />;
  return (
    <LightboxImage
      source={source}
      alt={alt}
      caption={inLink ? undefined : alt || undefined}
      zoom={!inLink}
      thumbClassName="max-h-60 max-w-[min(24rem,100%)] rounded border border-border object-contain"
    />
  );
}

/**
 * react-markdown's own sanitiser, plus `file:`: it drops every protocol it
 * does not know to an empty string, and `file:///…` is a host path that
 * `localFilePath` turns into the same download route as `/…`.
 */
function urlTransform(url: string): string {
  return /^file:/i.test(url) ? url : defaultUrlTransform(url);
}

/**
 * Whether a ```mermaid fence in a message is drawn: the `diagrams` pref of the
 * device whose transcript this is, provided by the view that read it. Off
 * outside one.
 */
export const DiagramRendering = createContext(false);

/**
 * The value a view provides for `DiagramRendering`, from its device's prefs:
 * drawn unless they say `source` (a server from before the pref sends none),
 * but not before they have been read — a reader who chose the source must not
 * have the diagram engine run on the agent's text while the prefs load, or
 * when they cannot be read at all.
 */
export function drawsDiagrams(prefs: { diagrams?: "rendered" | "source" } | undefined): boolean {
  return prefs !== undefined && prefs.diagrams !== "source";
}

/** The little of hast's shape this file reads: a fenced block is a `pre` with one `code`. */
interface HastNode {
  type: string;
  tagName?: string;
  value?: string;
  properties?: { className?: unknown };
  children?: HastNode[];
}

function hastText(node: HastNode): string {
  if (node.type === "text") return node.value ?? "";
  return (node.children ?? []).map(hastText).join("");
}

/** Whether `code` is rendered inside a fenced code block rather than inline prose. */
const InCodeBlock = createContext(false);

/** Extract the language info string and raw source text from a fenced `<pre><code>` node. */
function fenceInfoOf(node: unknown): { lang: string | null; text: string } {
  if (node === null || typeof node !== "object") return { lang: null, text: "" };
  const pre = node as HastNode;
  const code = (pre.children ?? []).find((child) => child.type === "element" && child.tagName === "code");
  if (!code) return { lang: null, text: hastText(pre) };
  const classes = code.properties?.className;
  const names = Array.isArray(classes) ? classes.map(String) : typeof classes === "string" ? classes.split(/\s+/) : [];
  const langClass = names.find((name) => /^language-/i.test(name));
  const lang = langClass ? langClass.slice("language-".length) : null;
  return { lang, text: hastText(code) };
}

/**
 * The source of a ```mermaid fence, taken from react-markdown's syntax tree,
 * or null for every other block (and for inline code, which never reaches a
 * `pre`). Matching the fence's info string here, rather than in `code`, is what
 * lets the whole `pre` be replaced by the diagram.
 */
function mermaidSourceOf(node: unknown): string | null {
  const { lang, text } = fenceInfoOf(node);
  if (!lang || !/^mermaid$/i.test(lang)) return null;
  return text;
}

/**
 * A fenced code block with a compact header and a concentric copy key:
 * 6px block corners (`rounded-md`), 4px inset from top/right (`1px` border + `3px`
 * header padding), and 2px copy button corners (`rounded-copy` = `6 - 4`),
 * transparent at rest and tinted on hover.
 */
function MarkdownCodeBlock({
  lang,
  text,
  children,
}: {
  lang: string | null;
  text: string;
  children: React.ReactNode;
}) {
  const { t } = useTranslation();
  const { copied, copy } = useCopy();
  const label = copied ? t("copied") : t("copy");
  return (
    <div data-code-block="" className="my-2 min-w-0 overflow-hidden rounded-md border border-border bg-tray">
      <div className="flex min-w-0 items-center justify-between gap-2 border-b border-border py-[3px] pr-[3px] pl-3">
        <span className="min-w-0 truncate font-mono text-2xs text-faint">{lang || t("code")}</span>
        <button
          type="button"
          data-code-copy=""
          onClick={() => copy(text.replace(/\n$/, ""))}
          aria-label={label}
          title={label}
          className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1.5 rounded-copy bg-transparent px-2 font-sans text-xs font-medium text-faint hover:bg-hover hover:text-fg"
        >
          {copied ? (
            <CheckIcon aria-hidden="true" className="size-3.5 shrink-0" />
          ) : (
            <CopyIcon aria-hidden="true" className="size-3.5 shrink-0" />
          )}
          <span>{label}</span>
        </button>
      </div>
      <InCodeBlock.Provider value={true}>
        <pre className="px-3 py-2.5 whitespace-pre-wrap break-words [overflow-wrap:anywhere]">{children}</pre>
      </InCodeBlock.Provider>
    </div>
  );
}

/**
 * A fenced block. Every block renders inside {@link MarkdownCodeBlock}; a
 * ```mermaid fence is drawn instead when diagrams are on and the engine can
 * read it, and falls back to the same code block in every other case.
 */
function MarkdownPre({ children, node }: React.ComponentProps<"pre"> & { node?: unknown }) {
  const renderDiagrams = useContext(DiagramRendering);
  const { lang, text } = fenceInfoOf(node);
  const source = mermaidSourceOf(node);
  const code = (
    <MarkdownCodeBlock lang={lang} text={text}>
      {children}
    </MarkdownCodeBlock>
  );
  if (!renderDiagrams || source === null) return code;
  return <MermaidBlock code={source} fallback={code} />;
}

/**
 * A table wider than the column pans sideways, and macOS draws no scrollbar
 * until the trackpad moves (and then only over the bottom edge, which on a
 * long table is below the fold). The fade at the right edge is what says
 * there is more to the right: it is there only while the table does overflow,
 * and goes once the end of it is in view.
 */
function MarkdownTable({ children }: React.ComponentProps<"table">) {
  const scroller = useRef<HTMLDivElement>(null);
  const [more, setMore] = useState(false);
  useEffect(() => {
    const el = scroller.current;
    const table = el?.firstElementChild;
    // jsdom lays nothing out, so the render tests keep this false.
    if (!el || !table || typeof ResizeObserver === "undefined") return;
    const read = () => setMore(el.scrollWidth > el.clientWidth + 1 && el.scrollLeft + el.clientWidth < el.scrollWidth - 1);
    read();
    const observer = new ResizeObserver(read);
    observer.observe(el);
    observer.observe(table);
    el.addEventListener("scroll", read, { passive: true });
    return () => {
      observer.disconnect();
      el.removeEventListener("scroll", read);
    };
  }, []);
  return (
    <div className="relative my-1.5">
      <div ref={scroller} className="table-scroll">
        <table className="w-max min-w-full border-collapse text-2xs">{children}</table>
      </div>
      {more && (
        <span
          aria-hidden="true"
          className="pointer-events-none absolute inset-y-0 right-0 w-8 bg-linear-to-l from-fg/20 to-transparent"
        />
      )}
    </div>
  );
}

const components: React.ComponentProps<typeof ReactMarkdown>["components"] = {
  h1: ({ children }) => <h1 className="mt-3 mb-1 text-sm font-semibold first:mt-0 text-pretty">{children}</h1>,
  h2: ({ children }) => <h2 className="mt-3 mb-1 text-transcript font-semibold first:mt-0 text-pretty">{children}</h2>,
  h3: ({ children }) => <h3 className="mt-2 mb-1 text-xs font-semibold first:mt-0 text-pretty">{children}</h3>,
  h4: ({ children }) => <h4 className="mt-2 mb-0.5 text-xs font-semibold first:mt-0 text-pretty">{children}</h4>,
  p: ({ children }) => <p className="my-1 first:mt-0 last:mb-0">{children}</p>,
  ul: ({ children }) => <ul className="my-1 list-[square] space-y-0.5 pl-4 marker:text-faint">{children}</ul>,
  ol: ({ children }) => <ol className="my-1 list-decimal space-y-0.5 pl-5 marker:font-mono marker:text-faint">{children}</ol>,
  li: ({ children }) => <li className="[&>p]:my-0">{children}</li>,
  a: ({ href, children }) => {
    const path = localFilePath(href);
    if (path) {
      return (
        <FileLink path={path}>
          <InLink.Provider value>{children}</InLink.Provider>
        </FileLink>
      );
    }
    return (
      <a href={href} target="_blank" rel="noreferrer" className="text-fg underline decoration-border-strong underline-offset-[3px] hover:decoration-fg">
        <InLink.Provider value>{children}</InLink.Provider>
      </a>
    );
  },
  img: ({ src, alt }) => <MarkdownImage src={typeof src === "string" ? src : undefined} alt={alt ?? ""} />,
  blockquote: ({ children }) => (
    <blockquote className="my-1 border-l border-border-strong pl-3 text-muted">{children}</blockquote>
  ),
  hr: () => <hr className="my-2 border-border" />,
  table: ({ children }) => <MarkdownTable>{children}</MarkdownTable>,
  th: ({ children }) => (
    <th className="min-w-24 border border-border bg-raised px-1.5 py-0.5 text-left font-semibold">{children}</th>
  ),
  td: ({ children }) => <td className="min-w-24 border border-border px-1.5 py-0.5 align-top">{children}</td>,
  code: function MarkdownCode({ className, children }) {
    const inBlock = useContext(InCodeBlock);
    const block = inBlock || /language-/.test(className ?? "");
    if (block) {
      return <code className={cn("block font-mono text-2xs leading-4.5", className)}>{children}</code>;
    }
    // A tint rather than an inset border: a border draws a fresh box around
    // every line an inline code span wraps onto, which reads as several chips
    // rather than one word. `slice` keeps the padding to the two ends.
    return <code className="rounded-xs bg-fg/10 px-1 py-px font-mono text-[0.9em] text-fg [box-decoration-break:slice]">{children}</code>;
  },
  pre: MarkdownPre,
};

/**
 * Whether LaTeX in a message is typeset: the `math` pref of the device whose
 * transcript this is, provided by the view that read it. Off outside one.
 */
export const MathRendering = createContext(false);

type MathKit = typeof import("@/components/markdown-math");

/** Anything that could open a formula: a `$`, `\(` or `\[`. A message without one never loads KaTeX. */
const MAY_HAVE_MATH = /\$|\\[([]/;

let mathKit: MathKit | undefined;
let mathLoad: Promise<MathKit | undefined> | undefined;

/**
 * Set the math kit directly, without the fetch (and its stylesheet), which is
 * what `loadMath` does once it has both. Exported for the render tests, which
 * have no bundler to load a chunk or a stylesheet with.
 */
export function installMath(kit: MathKit) {
  mathKit = kit;
  mathLoad = Promise.resolve(kit);
}

/**
 * KaTeX and its stylesheet, fetched once for the page. A failed fetch (a
 * chunk gone after a deploy, the network down) leaves messages as written and
 * is tried again by the next message that asks.
 */
function loadMath(): Promise<MathKit | undefined> {
  mathLoad ??= Promise.all([import("@/components/markdown-math"), import("katex/dist/katex.min.css")]).then(
    ([kit]) => {
      installMath(kit);
      return kit;
    },
    () => {
      mathLoad = undefined;
      return undefined;
    },
  );
  return mathLoad;
}

/** The math kit when `text` should be typeset and it has loaded; until then, nothing. */
function useMathKit(text: string): MathKit | undefined {
  const wanted = useContext(MathRendering) && MAY_HAVE_MATH.test(text);
  const [kit, setKit] = useState(mathKit);
  useEffect(() => {
    if (!wanted || kit) return;
    let live = true;
    void loadMath().then((loaded) => {
      if (live && loaded) setKit(loaded);
    });
    return () => {
      live = false;
    };
  }, [wanted, kit]);
  return wanted ? (kit ?? mathKit) : undefined;
}

/** The part of an mdast node the line-break pass reads and writes. */
type MdNode = { type: string; value?: string; children?: MdNode[] };

/**
 * Each newline inside a paragraph as a line break, where markdown draws a
 * soft break as a space. Code, inline code and raw HTML keep their text in
 * `value` rather than in `text` children, so their newlines stay as typed.
 */
function keepLineBreaks(node: MdNode): void {
  if (!node.children) return;
  node.children = node.children.flatMap((child): MdNode[] => {
    if (child.type !== "text" || !child.value?.includes("\n")) {
      keepLineBreaks(child);
      return [child];
    }
    return child.value
      .split(/\r?\n/)
      .flatMap((line, i): MdNode[] => (i === 0 ? [{ type: "text", value: line }] : [{ type: "break" }, { type: "text", value: line }]));
  });
}
const remarkLineBreaks = () => keepLineBreaks;

const PLAIN = [gfm];
const LINES = [gfm, remarkLineBreaks];

/**
 * Copy the TeX of the formula a click (or Enter or Space on a focused one)
 * landed on, then say so on the formula for a moment. One handler for the
 * whole message rather than one per formula: the formulas are KaTeX's markup,
 * drawn from hast, with nowhere to hang their own. Not a click that ends a
 * text selection: that one is someone selecting.
 */
function copyFormula(event: React.MouseEvent | React.KeyboardEvent, copied: string) {
  const formula = (event.target as Element).closest?.("[data-tex]");
  if (!(formula instanceof HTMLElement) || !event.currentTarget.contains(formula)) return;
  if (event.type === "keydown") {
    const { key } = event as React.KeyboardEvent;
    if (event.target !== formula || (key !== "Enter" && key !== " ")) return;
  } else if (window.getSelection()?.toString()) {
    return;
  }
  // A formula in a link's text copies rather than follows the link.
  event.preventDefault();
  navigator.clipboard?.writeText(formula.dataset.tex ?? "").then(
    () => {
      formula.dataset.copied = copied;
      setTimeout(() => delete formula.dataset.copied, 1500);
    },
    () => {
      // Clipboard refused (no permission, or not a secure context): nothing
      // was copied, so nothing says it was.
    },
  );
}

type RemarkPlugins = NonNullable<React.ComponentProps<typeof ReactMarkdown>["remarkPlugins"]>;
type RehypePlugins = React.ComponentProps<typeof ReactMarkdown>["rehypePlugins"];

/**
 * One memoized Markdown block rendered directly as a Fragment (no wrapper div)
 * so sibling margins and `first:mt-0` / `last:mb-0` match a single-pass render.
 */
const MarkdownBlock = memo(function MarkdownBlock({
  text,
  remarkPlugins,
  rehypePlugins,
  prepareMath,
}: {
  text: string;
  remarkPlugins: RemarkPlugins;
  rehypePlugins: RehypePlugins;
  prepareMath?: (s: string) => string;
}) {
  return (
    <ReactMarkdown
      remarkPlugins={remarkPlugins}
      rehypePlugins={rehypePlugins}
      components={components}
      urlTransform={urlTransform}
    >
      {prepareMath ? prepareMath(text) : text}
    </ReactMarkdown>
  );
});

/**
 * Thresholds above which an unclosed trailing streaming block (such as a long
 * GFM table) throttles `ReactMarkdown` re-parses while keeping genuine rendered
 * Markdown nodes on screen and flushing immediately on block close or stream end.
 */
export const LARGE_STREAM_TAIL_CHARS = 2048;
export const LARGE_STREAM_TAIL_LINES = 40;
export const LARGE_STREAM_TAIL_THROTTLE_MS = 250;

function isLargeTailBlock(block: string): boolean {
  if (block.length >= LARGE_STREAM_TAIL_CHARS) return true;
  let lines = 1;
  for (let pos = block.indexOf("\n"); pos >= 0; pos = block.indexOf("\n", pos + 1)) {
    if (++lines >= LARGE_STREAM_TAIL_LINES) return true;
  }
  return false;
}

/**
 * `lineBreaks` keeps every newline the writer typed as a new line: a person's
 * message, where Enter means one. An agent's reply is markdown as written,
 * its single newlines soft.
 *
 * `streaming` splits the text at safe top-level blank-line boundaries and
 * memoizes each block individually so completed leading blocks are never
 * re-parsed while the tail streams in.
 */
export const Markdown = memo(function Markdown({
  text,
  className,
  lineBreaks = false,
  streaming = false,
}: {
  text: string;
  className?: string;
  lineBreaks?: boolean;
  streaming?: boolean;
}) {
  const { t } = useTranslation();
  const math = useMathKit(text);
  const copied = t("copied");
  const copyTitle = t("click to copy the TeX");
  const plain = lineBreaks ? LINES : PLAIN;
  const remarkPlugins = useMemo<RemarkPlugins>(
    () => (math ? [...plain, ...math.remarkPlugins] : plain),
    [math, plain],
  );
  const rehypePlugins = useMemo<RehypePlugins>(
    () => (math ? [[math.rehypeTypeset, { copyTitle }]] : undefined),
    [math, copyTitle],
  );
  const handleFormulaEvent = useCallback(
    (event: React.MouseEvent | React.KeyboardEvent) => copyFormula(event, copied),
    [copied],
  );
  // Keep the already-mounted memoized blocks intact when a streaming message
  // settles into its persisted final state with the exact same text, avoiding
  // an unnecessary full-document re-parse and DOM remount at stream end.
  const streamedTextRef = useRef<string | null>(null);
  if (streaming) {
    streamedTextRef.current = text;
  } else if (streamedTextRef.current !== text) {
    streamedTextRef.current = null;
  }
  const useBlocks = streaming || streamedTextRef.current === text;
  const splitterRef = useRef<((value: string) => string[]) | null>(null);
  const blocks = useMemo(() => {
    if (!useBlocks) {
      splitterRef.current = null;
      return null;
    }
    splitterRef.current ??= createMarkdownBlockSplitter();
    return splitterRef.current(text);
  }, [useBlocks, text]);

  // Throttle re-parses of an oversized, still-open tail block during streaming
  // without changing its rendered node structure; flush immediately when the
  // block closes or streaming ends.
  const [, setTailFlushTick] = useState(0);
  const tailThrottleRef = useRef<{ blockIndex: number; displayedTail: string; lastCommitAt: number } | null>(null);
  let displayedTail: string | null = null;
  let pendingThrottleDelayMs: number | null = null;

  if (streaming && blocks && blocks.length > 0) {
    const tailIndex = blocks.length - 1;
    const rawTail = blocks[tailIndex]!;
    const prev = tailThrottleRef.current;
    const now = Date.now();
    const canThrottle =
      prev !== null &&
      prev.blockIndex === tailIndex &&
      isLargeTailBlock(rawTail) &&
      rawTail.startsWith(prev.displayedTail);
    if (!canThrottle) {
      tailThrottleRef.current = { blockIndex: tailIndex, displayedTail: rawTail, lastCommitAt: now };
      displayedTail = rawTail;
    } else if (rawTail === prev.displayedTail) {
      displayedTail = prev.displayedTail;
    } else {
      const elapsed = now - prev.lastCommitAt;
      if (elapsed >= LARGE_STREAM_TAIL_THROTTLE_MS) {
        tailThrottleRef.current = { blockIndex: tailIndex, displayedTail: rawTail, lastCommitAt: now };
        displayedTail = rawTail;
      } else {
        displayedTail = prev.displayedTail;
        pendingThrottleDelayMs = Math.max(1, LARGE_STREAM_TAIL_THROTTLE_MS - elapsed);
      }
    }
  } else {
    tailThrottleRef.current = null;
  }

  useEffect(() => {
    if (pendingThrottleDelayMs === null) return;
    const id = setTimeout(() => setTailFlushTick((n) => n + 1), pendingThrottleDelayMs);
    return () => clearTimeout(id);
  }, [pendingThrottleDelayMs, text]);

  return (
    <div
      className={cn("min-w-0 text-transcript leading-transcript break-words max-md:text-sm max-md:leading-5.5", className)}
      onClick={math ? handleFormulaEvent : undefined}
      onKeyDown={math ? handleFormulaEvent : undefined}
    >
      {blocks ? (
        blocks.map((block, i) => (
          <MarkdownBlock
            key={i}
            text={displayedTail !== null && i === blocks.length - 1 ? displayedTail : block}
            remarkPlugins={remarkPlugins}
            rehypePlugins={rehypePlugins}
            prepareMath={math?.prepareMath}
          />
        ))
      ) : (
        <MarkdownBlock
          text={text}
          remarkPlugins={remarkPlugins}
          rehypePlugins={rehypePlugins}
          prepareMath={math?.prepareMath}
        />
      )}
    </div>
  );
});
