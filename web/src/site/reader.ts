/*
 * What a public page's first frame depends on, besides its language: the
 * theme the reader chose, whether they asked for less motion, and the system
 * their browser reports. The site build cannot know any of it, so it draws the
 * parts that differ once for every value, side by side, each naming the values
 * it is for (`web/build/site-fold.ts`):
 *
 *     <div data-reader="offer=all">…</div>
 *     <div data-reader="offer=mac">…</div>
 *
 * A script in the page's head says which reader this is before anything is
 * painted (`boot.ts`), and the page's own stylesheet shows that one
 * ({@link readerCss}). With no script the first value's shows. When React
 * takes the page over, the others go ({@link settle}), and what is left is
 * exactly what React draws for this reader.
 *
 * Every value is read with the functions the pages themselves read it with.
 */
import { browserHints, DEFAULT_OS, detectKind, heroOffer, osForKind } from "@/features/landing/detect";
import { AVAILABILITY, DOWNLOAD_OSES, osOfSearch } from "@/features/landing/get-droppen";
import { storedThemeMode } from "@/lib/theme";

/** Every value of each, the one drawn for a reader nothing is known of first. */
export const READER_VALUES = {
  /** The theme button's icon and name. The colours themselves are CSS (`.dark`, set by the shell's own script). */
  theme: ["auto", "light", "dark"],
  /** Whether the figures move. */
  motion: ["full", "reduce"],
  /** The landing page's way in (`HeroOffer`). */
  offer: ["all", "mac", "linux", "windows", "phone"],
  /** The download page's system: the one `?os=` names, else the reader's. */
  os: DOWNLOAD_OSES,
} as const;

export type Dimension = keyof typeof READER_VALUES;
export type Reader = { [D in Dimension]: (typeof READER_VALUES)[D][number] };

export const READER_ATTR = "data-reader";
/** On `<html>` while the page waits, unseen, for its reader's own language, or to be opened at the section its address names. */
export const HOLD_ATTR = "data-reader-hold";

export function dimensions(): Dimension[] {
  return Object.keys(READER_VALUES) as Dimension[];
}

/** The reader nothing is known of: what the page shows with no scripts. */
export function anyReader(): Reader {
  return { theme: READER_VALUES.theme[0], motion: READER_VALUES.motion[0], offer: READER_VALUES.offer[0], os: DEFAULT_OS };
}

function theme(): Reader["theme"] {
  try {
    return storedThemeMode();
  } catch {
    return "auto";
  }
}

/** This browser's. */
export function readReader(): Reader {
  const kind = detectKind(browserHints() ?? { userAgent: "" });
  return {
    theme: theme(),
    motion: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "reduce" : "full",
    offer: heroOffer(kind, AVAILABILITY),
    os: osOfSearch(location.search) ?? osForKind(kind) ?? DEFAULT_OS,
  };
}

/** `offer=mac`, as an element lists the values it is for. */
export function token(dimension: Dimension, value: string): string {
  return `${dimension}=${value}`;
}

/** Leave in `root` only what is for `reader`, with no trace of the rest. */
export function settle(root: ParentNode, reader: Reader): void {
  for (const el of root.querySelectorAll(`[${READER_ATTR}]`)) {
    const tokens = el.getAttribute(READER_ATTR)!.split(" ");
    const dimension = tokens[0]!.split("=")[0] as Dimension;
    if (tokens.includes(token(dimension, reader[dimension]))) el.removeAttribute(READER_ATTR);
    else el.remove();
  }
}

/** The rules that show one drawing of each part, by the attributes `boot.ts` sets on `<html>`. */
export function readerCss(): string {
  const rules = dimensions().flatMap((dimension) => {
    const others = (value: string) => `[${READER_ATTR}^="${dimension}="]:not([${READER_ATTR}~="${token(dimension, value)}"])`;
    const attr = `${READER_ATTR}-${dimension}`;
    return [
      `html:not([${attr}]) ${others(anyReader()[dimension])}`,
      ...READER_VALUES[dimension].map((value) => `html[${attr}="${value}"] ${others(value)}`),
    ];
  });
  return `${rules.join(",")}{display:none!important}html[${HOLD_ATTR}] #root{visibility:hidden}`;
}

/** Take `boot.ts`'s attributes off `<html>` again. */
export function forget(html: Element): void {
  html.removeAttribute(HOLD_ATTR);
  for (const dimension of dimensions()) html.removeAttribute(`${READER_ATTR}-${dimension}`);
}
