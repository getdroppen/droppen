import { Fragment, type ComponentProps } from "react";
import { cn } from "@/lib/cn";

/**
 * Longest segment kept intact with `whitespace-nowrap`. At 320px in the
 * narrowest SettingsTableRow value cell (`ja` / `en`, ~119px at 12px mono),
 * 16 chars (~112px) fit without horizontal overflow while keeping common
 * hyphenated segments (e.g. `remote-hand/`, `droppen-app/`) unbroken.
 */
export const MAX_NOWRAP_SEGMENT_LENGTH = 16;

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

/**
 * Renders a filesystem path inline so that:
 * - when it does not fit the remaining width of the current line, the whole
 *   path moves onto the next line intact (`inline-block max-w-full`);
 * - when it still exceeds the container width, it breaks after `/` (or `\`)
 *   via `<wbr>`, keeping segments up to {@link MAX_NOWRAP_SEGMENT_LENGTH} chars
 *   intact while allowing longer segments to wrap via `overflow-wrap: anywhere`;
 * - inner segments remain inline so browser Find (`Cmd+F` / `window.find`)
 *   matches across `/` boundaries, and selecting/copying yields the exact
 *   original path with zero extra spaces or invisible characters.
 */
export function BreakablePath({
  path,
  className,
  ...props
}: Omit<ComponentProps<"span">, "children"> & { path: string }) {
  const segments = splitPathSegments(path);
  return (
    <span
      data-breakable-path=""
      className={cn("inline-block max-w-full align-baseline [overflow-wrap:anywhere]", className)}
      {...props}
    >
      {segments.map((segment, index) => (
        <Fragment key={index}>
          <span className={segment.length <= MAX_NOWRAP_SEGMENT_LENGTH ? "whitespace-nowrap" : undefined}>
            {segment}
          </span>
          {index < segments.length - 1 && <wbr />}
        </Fragment>
      ))}
    </span>
  );
}
