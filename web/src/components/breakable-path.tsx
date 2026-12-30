import { Fragment, useEffect, useLayoutEffect, useRef, type ComponentProps } from "react";
import { cn } from "@/lib/cn";

const useIsomorphicLayoutEffect = typeof window === "undefined" ? useEffect : useLayoutEffect;

/**
 * Splits a filesystem path into segments whose break opportunities fall
 * immediately after `/` or `\`. Leading separators stay attached to the first
 * component (e.g. `"/Users/"`) so a lone slash is never stranded at the end of
 * a line. Joining the returned segments always equals the input verbatim.
 */
export function splitPathSegments(path: string): string[] {
  if (!path) return [];
  const raw = path.split(/(?<=[/\\])/).filter((part) => part.length > 0);
  const segments: string[] = [];
  let leadingSeparators = "";
  for (const part of raw) {
    if (segments.length === 0 && /^[/\\]+$/.test(part)) {
      leadingSeparators += part;
    } else {
      segments.push(leadingSeparators + part);
      leadingSeparators = "";
    }
  }
  if (leadingSeparators) segments.push(leadingSeparators);
  return segments;
}

/** Nearest non-inline ancestor whose width bounds line wrapping. */
function containingBlockOf(el: HTMLElement): HTMLElement | null {
  let node = el.parentElement;
  while (node && getComputedStyle(node).display === "inline") {
    node = node.parentElement;
  }
  return node;
}

/** Available inline width inside `el`'s container, accounting for auto-layout tables. */
function availableWidthFor(el: HTMLElement): number {
  const container = containingBlockOf(el);
  if (!container) return 0;
  const cs = getComputedStyle(container);
  const pad = parseFloat(cs.paddingLeft) + parseFloat(cs.paddingRight);
  const td = el.closest("td");
  const table = td?.closest("table");
  const tableBox = table?.parentElement;
  if (td && table && tableBox) {
    const otherCols = Math.max(0, table.getBoundingClientRect().width - td.getBoundingClientRect().width);
    return Math.max(0, tableBox.clientWidth - otherCols - pad);
  }
  return Math.max(0, container.clientWidth - pad);
}

/**
 * Renders a filesystem path inline so that:
 * - when it does not fit the remaining width of the current line, the whole
 *   path moves onto the next line intact;
 * - when it still exceeds the container width, it breaks after `/` (or `\`)
 *   via `<wbr>` while keeping segments that fit on one line intact;
 * - if a single segment by itself is wider than the container, that segment
 *   falls back to normal wrapping (`overflow-wrap: anywhere`) so it never
 *   causes horizontal overflow;
 * - inner segments remain `display: inline` so browser Find (`Cmd+F` /
 *   `window.find`) matches across `/` boundaries, and selecting/copying yields
 *   the exact original path with zero extra spaces or invisible characters.
 */
export function BreakablePath({
  path,
  className,
  ...props
}: Omit<ComponentProps<"span">, "children"> & { path: string }) {
  const outerRef = useRef<HTMLSpanElement>(null);
  const segments = splitPathSegments(path);

  useIsomorphicLayoutEffect(() => {
    const el = outerRef.current;
    if (!el) return;

    const syncOverflowFallback = () => {
      const segs = el.querySelectorAll<HTMLSpanElement>("[data-path-segment]");
      if (segs.length === 0) return;
      for (const seg of segs) seg.style.whiteSpace = "";
      const avail = availableWidthFor(el);
      if (avail <= 0) return;
      for (const seg of segs) {
        if (seg.getBoundingClientRect().width > avail + 0.5) {
          seg.style.whiteSpace = "normal";
        }
      }
    };

    syncOverflowFallback();

    const td = el.closest("td");
    const observed = td?.closest("table")?.parentElement ?? containingBlockOf(el);
    let observer: ResizeObserver | null = null;
    if (observed && typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(syncOverflowFallback);
      observer.observe(observed);
    }

    let alive = true;
    void document.fonts?.ready.then(() => {
      if (alive) syncOverflowFallback();
    });

    return () => {
      alive = false;
      observer?.disconnect();
    };
  }, [path]);

  return (
    <span
      ref={outerRef}
      data-breakable-path=""
      className={cn("inline-block max-w-full align-baseline [overflow-wrap:anywhere]", className)}
      {...props}
    >
      {segments.map((segment, index) => (
        <Fragment key={index}>
          <span data-path-segment="" className="whitespace-nowrap">
            {segment}
          </span>
          {index < segments.length - 1 && <wbr />}
        </Fragment>
      ))}
    </span>
  );
}
