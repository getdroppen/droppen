import assert from "node:assert/strict";
import test from "node:test";
import {
  installViewportEmulation,
  rewriteMediaQueryForWidth,
  setEmulatedViewport,
  type MatchMediaHost,
} from "../preview/viewport-emulation";

test("rewriteMediaQueryForWidth leaves non-width media queries untouched", () => {
  assert.equal(rewriteMediaQueryForWidth("(prefers-color-scheme: dark)", 390), null);
  assert.equal(rewriteMediaQueryForWidth("(prefers-reduced-motion: reduce)", 390), null);
  assert.equal(rewriteMediaQueryForWidth("(hover: hover)", 1440), null);
  assert.equal(rewriteMediaQueryForWidth("print", 390), null);
});

test("rewriteMediaQueryForWidth evaluates Tailwind v4 range syntax", () => {
  // md: (48rem = 768px)
  assert.equal(rewriteMediaQueryForWidth("(width >= 48rem)", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("(width >= 48rem)", 768), "all");
  assert.equal(rewriteMediaQueryForWidth("(width >= 48rem)", 1440), "all");

  // max-md:
  assert.equal(rewriteMediaQueryForWidth("(width < 48rem)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("(width < 48rem)", 768), "not all");
  assert.equal(rewriteMediaQueryForWidth("(width < 48rem)", 1440), "not all");

  // max-[480px]:
  assert.equal(rewriteMediaQueryForWidth("(width < 480px)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("(width < 480px)", 600), "not all");

  // min-[480px]:max-md: (both compound and double-bound forms)
  assert.equal(rewriteMediaQueryForWidth("(width >= 480px) and (width < 48rem)", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("(width >= 480px) and (width < 48rem)", 600), "all");
  assert.equal(rewriteMediaQueryForWidth("(width >= 480px) and (width < 48rem)", 1440), "not all");

  assert.equal(rewriteMediaQueryForWidth("(480px <= width < 48rem)", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("(480px <= width < 48rem)", 600), "all");
  assert.equal(rewriteMediaQueryForWidth("(480px <= width < 48rem)", 1440), "not all");
});

test("rewriteMediaQueryForWidth evaluates classic min-width / max-width and not queries", () => {
  assert.equal(rewriteMediaQueryForWidth("(min-width: 768px)", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("(min-width: 768px)", 1440), "all");
  assert.equal(rewriteMediaQueryForWidth("(max-width: 767px)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("(max-width: 767px)", 1440), "not all");

  // Tailwind / LightningCSS negated queries
  assert.equal(rewriteMediaQueryForWidth("not all and (min-width: 48rem)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("not all and (min-width: 48rem)", 1440), "not all");
  assert.equal(rewriteMediaQueryForWidth("not (width >= 48rem)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("not (width >= 48rem)", 1440), "not all");
});

test("rewriteMediaQueryForWidth preserves non-width clauses and comma lists", () => {
  assert.equal(
    rewriteMediaQueryForWidth("screen and (min-width: 768px) and (prefers-reduced-motion: reduce)", 390),
    "not all",
  );
  assert.equal(
    rewriteMediaQueryForWidth("screen and (min-width: 768px) and (prefers-reduced-motion: reduce)", 1440),
    "screen and (prefers-reduced-motion: reduce)",
  );
  assert.equal(rewriteMediaQueryForWidth("(min-width: 768px), print", 390), "print");
  assert.equal(rewriteMediaQueryForWidth("(min-width: 768px), print", 1440), "all");
  assert.equal(rewriteMediaQueryForWidth("((width >= 48rem))", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("((width >= 48rem))", 1440), "all");
});

interface FakeMql extends MediaQueryList {
  setNativeMatches(next: boolean): void;
  nativeListenerCount(): number;
}

function createFakeMatchMediaHost(initial: Record<string, boolean>) {
  const created = new Map<string, FakeMql>();

  const makeMql = (query: string): FakeMql => {
    let matches = initial[query] ?? false;
    const listeners = new Set<EventListenerOrEventListenerObject>();
    const mql: FakeMql = {
      media: query,
      get matches() {
        return matches;
      },
      onchange: null,
      addEventListener(type: string, listener: EventListenerOrEventListenerObject | null) {
        if (type === "change" && listener) listeners.add(listener);
      },
      removeEventListener(type: string, listener: EventListenerOrEventListenerObject | null) {
        if (type === "change" && listener) listeners.delete(listener);
      },
      addListener(listener) {
        if (listener) listeners.add(listener as EventListener);
      },
      removeListener(listener) {
        if (listener) listeners.delete(listener as EventListener);
      },
      dispatchEvent() {
        return true;
      },
      setNativeMatches(next: boolean) {
        matches = next;
        const ev = new Event("change");
        Object.defineProperties(ev, {
          matches: { value: next, enumerable: true },
          media: { value: query, enumerable: true },
        });
        for (const fn of [...listeners]) {
          if (typeof fn === "function") fn.call(mql, ev);
          else fn.handleEvent(ev);
        }
      },
      nativeListenerCount() {
        return listeners.size;
      },
    };
    created.set(query, mql);
    return mql;
  };

  const nativeMatchMedia = (query: string): MediaQueryList => created.get(query) ?? makeMql(query);
  const host: MatchMediaHost = { matchMedia: nativeMatchMedia };
  return { host, nativeMatchMedia, created };
}

test("installViewportEmulation wraps width queries, passes non-width queries through, and dispatches change events", () => {
  const { host, nativeMatchMedia, created } = createFakeMatchMediaHost({
    "(min-width: 768px)": true,
    "(prefers-color-scheme: dark)": true,
    "(prefers-reduced-motion: reduce)": true,
  });

  const uninstall = installViewportEmulation(host);
  try {
    // Non-width queries pass straight through to the native MediaQueryList instance
    const darkMql = host.matchMedia("(prefers-color-scheme: dark)");
    assert.equal(darkMql, created.get("(prefers-color-scheme: dark)"));
    assert.equal(darkMql.matches, true);

    // Width query tracks native value under "full", flips under "mobile" / "desktop"
    const desktopMql = host.matchMedia("(min-width: 768px)");
    assert.equal(desktopMql.media, "(min-width: 768px)");
    assert.equal(desktopMql.matches, true);

    const listenerEvents: boolean[] = [];
    const onchangeEvents: boolean[] = [];
    const objectEvents: boolean[] = [];
    const fnListener = (ev: MediaQueryListEvent) => listenerEvents.push(ev.matches);
    const objListener: EventListenerObject = {
      handleEvent(ev) {
        objectEvents.push((ev as MediaQueryListEvent).matches);
      },
    };
    desktopMql.addEventListener("change", fnListener);
    desktopMql.addEventListener("change", objListener);
    desktopMql.onchange = (ev) => onchangeEvents.push(ev.matches);
    assert.equal(created.get("(min-width: 768px)")?.nativeListenerCount(), 1);

    setEmulatedViewport("mobile");
    assert.equal(desktopMql.matches, false);
    assert.deepEqual(listenerEvents, [false]);
    assert.deepEqual(objectEvents, [false]);
    assert.deepEqual(onchangeEvents, [false]);

    // Compound width + non-width query evaluates width and delegates the remaining clause
    const compoundMql = host.matchMedia("(min-width: 768px) and (prefers-reduced-motion: reduce)");
    assert.equal(compoundMql.matches, false);
    setEmulatedViewport("desktop");
    assert.equal(compoundMql.matches, true);
    assert.equal(desktopMql.matches, true);
    assert.deepEqual(listenerEvents, [false, true]);
    assert.deepEqual(onchangeEvents, [false, true]);

    // Unsubscribing stops future change events and releases the native listener
    desktopMql.removeEventListener("change", fnListener);
    desktopMql.removeEventListener("change", objListener);
    desktopMql.onchange = null;
    assert.equal(created.get("(min-width: 768px)")?.nativeListenerCount(), 0);

    setEmulatedViewport("mobile");
    assert.deepEqual(listenerEvents, [false, true]);
    assert.deepEqual(onchangeEvents, [false, true]);

    // Returning to "full" restores native matches
    setEmulatedViewport("full");
    assert.equal(desktopMql.matches, true);
    created.get("(min-width: 768px)")?.setNativeMatches(false);
    assert.equal(desktopMql.matches, false);
  } finally {
    uninstall();
  }

  // Uninstall restores original matchMedia reference
  assert.equal(host.matchMedia, nativeMatchMedia);
});
