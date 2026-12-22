// A real DOM (jsdom) for the tests that drive a control the way a person does
// — pointer, keys, focus: Base UI's select needs focus management, `matches`,
// real events and a document to portal into. Still no layout: every box measures 0×0, so what is pinned
// here is behaviour and markup; a test about where a popup lands lays out the
// boxes it needs itself (`select-placement.test.tsx`).
//
// Install once per test file, before React or the components load.
import assertLegacy from "node:assert";
import assertStrict from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";
import { JSDOM } from "jsdom";

const INSPECT_CUSTOM = Symbol.for("nodejs.util.inspect.custom");
const DOM_SUMMARY = Symbol.for("droppen.test.domSummary");
const ASSERT_PATCHED = Symbol.for("droppen.test.cheapDomAssertPatched");

const KEY_ATTRS = ["role", "aria-label", "data-testid", "type", "name", "href"] as const;
const MAX_ATTR_VALUE = 40;
const MAX_TEXT = 40;
const MAX_SUMMARY = 220;
const MAX_SCAN_OBJECTS = 200;
const DOM_TO_STRING_TAG_RE = /^(?:HTML|SVG|XML|MathML).*Element$|^(?:Element|Node|Text|Comment|Document|DocumentFragment|ShadowRoot|Window|Attr|CDATASection|ProcessingInstruction|DocumentType)$/;

function truncate(text: string, max: number): string {
  if (text.length <= max) return text;
  return `${text.slice(0, max - 1)}…`;
}

function summarizeDomNode(node: unknown): string {
  try {
    const n = node as {
      nodeType?: number;
      nodeName?: string;
      tagName?: string;
      id?: string;
      attributes?: ArrayLike<{ name: string; value: string }>;
      getAttribute?: (name: string) => string | null;
      textContent?: string | null;
      childNodes?: ArrayLike<unknown>;
      URL?: string;
    };
    if (n.nodeType === 1) {
      const tag = (n.tagName ?? n.nodeName ?? "element").toLowerCase();
      const parts: string[] = [tag];
      const id = typeof n.getAttribute === "function" ? n.getAttribute("id") : n.id;
      if (id) parts[0] = `${tag}#${truncate(id, MAX_ATTR_VALUE)}`;

      const seen = new Set<string>(["id"]);
      let dataCount = 0;
      const addAttr = (name: string, value: string) => {
        if (seen.has(name)) return;
        seen.add(name);
        parts.push(value === "" ? name : `${name}=${JSON.stringify(truncate(value, MAX_ATTR_VALUE))}`);
      };

      if (typeof n.getAttribute === "function") {
        for (const key of KEY_ATTRS) {
          const v = n.getAttribute(key);
          if (v !== null) addAttr(key, v);
        }
      }
      if (n.attributes) {
        for (let i = 0; i < n.attributes.length && dataCount < 4; i++) {
          const attr = n.attributes[i];
          if (!attr || !attr.name.startsWith("data-") || seen.has(attr.name)) continue;
          addAttr(attr.name, attr.value);
          dataCount++;
        }
      }
      const cls = typeof n.getAttribute === "function" ? n.getAttribute("class") : null;
      if (cls) addAttr("class", cls);

      const rawText = typeof n.textContent === "string" ? n.textContent.replace(/\s+/g, " ").trim() : "";
      const open = `<${parts.join(" ")}>`;
      if (!rawText) return truncate(open, MAX_SUMMARY);
      return truncate(`${open}${JSON.stringify(truncate(rawText, MAX_TEXT))}</${tag}>`, MAX_SUMMARY);
    }
    if (n.nodeType === 3) {
      const text = typeof n.textContent === "string" ? n.textContent.replace(/\s+/g, " ").trim() : "";
      return `#text(${JSON.stringify(truncate(text, MAX_TEXT))})`;
    }
    if (n.nodeType === 8) {
      const text = typeof n.textContent === "string" ? n.textContent.replace(/\s+/g, " ").trim() : "";
      return `<!-- ${truncate(text, MAX_TEXT)} -->`;
    }
    if (n.nodeType === 9) {
      return `#document(${n.URL ? truncate(String(n.URL), 80) : ""})`;
    }
    if (n.nodeType === 11) {
      return `#document-fragment(${n.childNodes?.length ?? 0} children)`;
    }
    return `[DOM ${n.nodeName ?? "Node"} nodeType=${String(n.nodeType)}]`;
  } catch {
    return "[DOM Node]";
  }
}

function summarizeWindow(win: unknown): string {
  try {
    const href = (win as { location?: { href?: unknown } }).location?.href;
    return `[Window ${href ? truncate(String(href), 80) : ""}]`;
  } catch {
    return "[Window]";
  }
}

function isDomObject(value: unknown): boolean {
  if (typeof value !== "object" || value === null) return false;
  try {
    if (typeof (value as Record<symbol, unknown>)[DOM_SUMMARY] === "function") return true;
    const tag = (value as Record<symbol, unknown>)[Symbol.toStringTag];
    return typeof tag === "string" && DOM_TO_STRING_TAG_RE.test(tag);
  } catch {
    return false;
  }
}

function summarizeDomObject(value: unknown): string {
  try {
    const custom = (value as Record<symbol, unknown>)[DOM_SUMMARY];
    if (typeof custom === "function") return (custom as (this: unknown) => string).call(value);
    const tag = (value as Record<symbol, unknown>)[Symbol.toStringTag];
    if (tag === "Window") return summarizeWindow(value);
  } catch {
    // Fall through to summarizeDomNode.
  }
  return summarizeDomNode(value);
}

function containsDomObject(root: unknown): boolean {
  if (typeof root !== "object" || root === null) return false;
  if (isDomObject(root)) return true;
  const seen = new WeakSet<object>();
  const stack: unknown[] = [root];
  let visited = 0;
  while (stack.length > 0 && visited < MAX_SCAN_OBJECTS) {
    const cur = stack.pop();
    if (typeof cur !== "object" || cur === null) continue;
    if (isDomObject(cur)) return true;
    if (seen.has(cur)) continue;
    seen.add(cur);
    visited++;
    try {
      if (Array.isArray(cur)) {
        for (let i = 0; i < cur.length && i < 64; i++) {
          try {
            stack.push(cur[i]);
          } catch {
            // Skip unreadable elements so throwing proxies/getters delegate to native assert.
          }
        }
      } else if (cur instanceof Set) {
        let i = 0;
        for (const item of cur) {
          if (++i > 64) break;
          stack.push(item);
        }
      } else if (cur instanceof Map) {
        let i = 0;
        for (const [k, v] of cur) {
          if (++i > 64) break;
          stack.push(k, v);
        }
      } else {
        const keys = Object.keys(cur);
        for (let i = 0; i < keys.length && i < 64; i++) {
          try {
            stack.push((cur as Record<string, unknown>)[keys[i]!]);
          } catch {
            // Skip throwing getters so non-DOM values delegate unchanged to native assert.
          }
        }
      }
    } catch {
      // Treat objects whose structural traps throw as non-DOM and let native assert handle them.
    }
  }
  return false;
}

function sanitizeForDiff(value: unknown, seen = new WeakMap<object, unknown>(), depth = 0): unknown {
  if (typeof value !== "object" || value === null) return value;
  if (isDomObject(value)) return summarizeDomObject(value);
  if (depth >= 8) return "[Object]";
  const cached = seen.get(value);
  if (cached !== undefined) return cached;
  if (Array.isArray(value)) {
    const out: unknown[] = [];
    seen.set(value, out);
    for (let i = 0; i < value.length; i++) out.push(sanitizeForDiff(value[i], seen, depth + 1));
    return out;
  }
  if (value instanceof Set) {
    const out = new Set<unknown>();
    seen.set(value, out);
    for (const item of value) out.add(sanitizeForDiff(item, seen, depth + 1));
    return out;
  }
  if (value instanceof Map) {
    const out = new Map<unknown, unknown>();
    seen.set(value, out);
    for (const [k, v] of value) out.set(sanitizeForDiff(k, seen, depth + 1), sanitizeForDiff(v, seen, depth + 1));
    return out;
  }
  if (Object.getPrototypeOf(value) === Object.prototype || Object.getPrototypeOf(value) === null) {
    const out: Record<string, unknown> = {};
    seen.set(value, out);
    for (const key of Object.keys(value)) {
      out[key] = sanitizeForDiff((value as Record<string, unknown>)[key], seen, depth + 1);
    }
    return out;
  }
  return value;
}

function formatPairForAssertion(actual: unknown, expected: unknown): [unknown, unknown] {
  const actualDom = isDomObject(actual);
  const expectedDom = isDomObject(expected);
  let a = actualDom ? summarizeDomObject(actual) : actual;
  let b = expectedDom ? summarizeDomObject(expected) : expected;
  if (a === b) {
    if (actualDom && expectedDom) {
      a = `${String(a)} [actual DOM node]`;
      b = `${String(b)} [expected DOM node]`;
    } else if (actualDom) {
      a = `[DOM] ${String(a)}`;
    } else if (expectedDom) {
      b = `[DOM] ${String(b)}`;
    }
  }
  return [a, b];
}

function failCheap(
  actual: unknown,
  expected: unknown,
  operator: string,
  message: string | Error | undefined,
  stackStartFn: (...args: never[]) => unknown,
): never {
  if (message instanceof Error) throw message;
  throw new assertStrict.AssertionError({
    message,
    actual,
    expected,
    operator,
    stackStartFn,
  });
}

function forwardOriginal(
  orig: (...args: unknown[]) => unknown,
  thisArg: unknown,
  args: IArguments,
  wrapper: (...args: never[]) => unknown,
): void {
  try {
    Reflect.apply(orig, thisArg, args);
  } catch (err) {
    // Strip our wrapper frame so non-DOM failure stacks start at the test's own
    // assertion line, while leaving caller-supplied Error messages untouched.
    if (err instanceof Error && err !== args[2] && typeof Error.captureStackTrace === "function") {
      try {
        Error.captureStackTrace(err, wrapper);
      } catch {
        // Ignore non-writable stack properties.
      }
    }
    throw err;
  }
}

function patchAssertModule(mod: typeof assertStrict | typeof assertLegacy, isStrict: boolean): void {
  const target = mod as unknown as Record<string | symbol, unknown>;
  if (target[ASSERT_PATCHED]) return;
  target[ASSERT_PATCHED] = true;

  const origEqual = mod.equal as (...args: unknown[]) => unknown;
  const origStrictEqual = mod.strictEqual as (...args: unknown[]) => unknown;
  const origNotEqual = mod.notEqual as (...args: unknown[]) => unknown;
  const origNotStrictEqual = mod.notStrictEqual as (...args: unknown[]) => unknown;
  const origDeepEqual = mod.deepEqual as (...args: unknown[]) => unknown;
  const origDeepStrictEqual = mod.deepStrictEqual as (...args: unknown[]) => unknown;
  const origNotDeepEqual = mod.notDeepEqual as (...args: unknown[]) => unknown;
  const origNotDeepStrictEqual = mod.notDeepStrictEqual as (...args: unknown[]) => unknown;

  const strictEq = function strictEqual(this: unknown, actual: unknown, expected: unknown, message?: string | Error): void {
    if (arguments.length < 2 || (!isDomObject(actual) && !isDomObject(expected))) {
      forwardOriginal(origStrictEqual, this, arguments, strictEq);
      return;
    }
    if (Object.is(actual, expected)) return;
    const [a, b] = formatPairForAssertion(actual, expected);
    failCheap(a, b, "strictEqual", message, strictEq);
  };

  const looseEq = function equal(this: unknown, actual: unknown, expected: unknown, message?: string | Error): void {
    if (arguments.length < 2 || (!isDomObject(actual) && !isDomObject(expected))) {
      forwardOriginal(origEqual, this, arguments, looseEq);
      return;
    }
    // biome-ignore lint/suspicious/noDoubleEquals: legacy node:assert.equal uses abstract equality
    if (actual == expected) return;
    const [a, b] = formatPairForAssertion(actual, expected);
    failCheap(a, b, "==", message, looseEq);
  };

  const notStrictEq = function notStrictEqual(this: unknown, actual: unknown, expected: unknown, message?: string | Error): void {
    if (arguments.length < 2 || (!isDomObject(actual) && !isDomObject(expected))) {
      forwardOriginal(origNotStrictEqual, this, arguments, notStrictEq);
      return;
    }
    if (!Object.is(actual, expected)) return;
    const s = summarizeDomObject(actual);
    failCheap(s, s, "notStrictEqual", message, notStrictEq);
  };

  const notLooseEq = function notEqual(this: unknown, actual: unknown, expected: unknown, message?: string | Error): void {
    if (arguments.length < 2 || (!isDomObject(actual) && !isDomObject(expected))) {
      forwardOriginal(origNotEqual, this, arguments, notLooseEq);
      return;
    }
    // biome-ignore lint/suspicious/noDoubleEquals: legacy node:assert.notEqual uses abstract inequality
    if (actual != expected) return;
    const [a, b] = formatPairForAssertion(actual, expected);
    failCheap(a, b, "!=", message, notLooseEq);
  };

  const deepStrictEq = function deepStrictEqual(this: unknown, actual: unknown, expected: unknown, message?: string | Error): void {
    if (arguments.length < 2 || (!containsDomObject(actual) && !containsDomObject(expected))) {
      forwardOriginal(origDeepStrictEqual, this, arguments, deepStrictEq);
      return;
    }
    if (isDeepStrictEqual(actual, expected)) return;
    failCheap(sanitizeForDiff(actual), sanitizeForDiff(expected), "deepStrictEqual", message, deepStrictEq);
  };

  const notDeepStrictEq = function notDeepStrictEqual(this: unknown, actual: unknown, expected: unknown, message?: string | Error): void {
    if (arguments.length < 2 || (!containsDomObject(actual) && !containsDomObject(expected))) {
      forwardOriginal(origNotDeepStrictEqual, this, arguments, notDeepStrictEq);
      return;
    }
    if (!isDeepStrictEqual(actual, expected)) return;
    const s = sanitizeForDiff(actual);
    failCheap(s, s, "notDeepStrictEqual", message, notDeepStrictEq);
  };

  target.strictEqual = strictEq;
  target.equal = isStrict ? strictEq : looseEq;
  target.notStrictEqual = notStrictEq;
  target.notEqual = isStrict ? notStrictEq : notLooseEq;
  target.deepStrictEqual = deepStrictEq;
  target.deepEqual = isStrict ? deepStrictEq : origDeepEqual;
  target.notDeepStrictEqual = notDeepStrictEq;
  target.notDeepEqual = isStrict ? notDeepStrictEq : origNotDeepEqual;
}

/**
 * Make jsdom DOM nodes and windows cheap in both `util.inspect` and
 * `node:assert` failure diffs.
 *
 * Node's `AssertionError` formats `actual`/`expected` with
 * `util.inspect(..., { customInspect: false, depth: 1000 })`, which walks
 * React's enumerable `__reactFiber$`/`__reactProps$` graph attached to every
 * mounted DOM node and can exhaust runner memory on a single failed
 * `assert.equal(el, null)`. Defining `nodejs.util.inspect.custom` handles
 * direct `util.inspect` / reporter output, and wrapping `node:assert`
 * comparison methods intercepts only calls with `>= 2` arguments where at least
 * one argument is (or contains) a DOM `Node` or `Window`, delegating all other
 * calls unchanged to the original method.
 *
 * Scope & known boundaries:
 * - Covers default imports (`import assert from "node:assert/strict"` and
 *   `import assert from "node:assert"`). Named imports (`import { equal } ...`)
 *   bypass the wrapper (none exist in `web/test/`).
 * - On legacy `node:assert`, non-strict `deepEqual` and `notDeepEqual` stay
 *   unwrapped (`web/test/` uses `node:assert/strict`).
 * - In `deepEqual`/`deepStrictEqual`, DOM scanning stops after
 *   `MAX_SCAN_OBJECTS` (200) visited objects and `sanitizeForDiff` clones only
 *   plain objects, arrays, `Map`, and `Set` (DOM nodes nested inside custom
 *   class instances are left as-is).
 * - Non-`Node` DOM collections (e.g. `NodeList`, `HTMLCollection`) passed
 *   directly to `equal` are not summarized (they hold no React fiber keys).
 */
export function installCheapDomInspect(win: unknown): void {
  const w = win as {
    Node?: { prototype?: Record<symbol, unknown> };
    Window?: { prototype?: Record<symbol, unknown> };
  };
  const nodeProto = w.Node?.prototype;
  if (nodeProto && !Object.prototype.hasOwnProperty.call(nodeProto, DOM_SUMMARY)) {
    const inspectNode = function (this: unknown): string {
      return summarizeDomNode(this);
    };
    Object.defineProperty(nodeProto, INSPECT_CUSTOM, { configurable: true, writable: true, value: inspectNode });
    Object.defineProperty(nodeProto, DOM_SUMMARY, { configurable: true, writable: true, value: inspectNode });
  }
  const winProto = w.Window?.prototype;
  if (winProto && !Object.prototype.hasOwnProperty.call(winProto, DOM_SUMMARY)) {
    const inspectWin = function (this: unknown): string {
      return summarizeWindow(this);
    };
    Object.defineProperty(winProto, INSPECT_CUSTOM, { configurable: true, writable: true, value: inspectWin });
    Object.defineProperty(winProto, DOM_SUMMARY, { configurable: true, writable: true, value: inspectWin });
  }
  patchAssertModule(assertStrict, true);
  patchAssertModule(assertLegacy, false);
}

/** Create a standalone `JSDOM` instance with cheap DOM inspection and assert diffs installed. */
export function createJsdom(
  html = "<!doctype html><html><head></head><body></body></html>",
  options?: ConstructorParameters<typeof JSDOM>[1],
): JSDOM {
  const dom = new JSDOM(html, options);
  installCheapDomInspect(dom.window);
  return dom;
}

let sharedFragmentDoc: Document | null = null;

/** Parse an HTML fragment inside a jsdom realm that has cheap DOM inspection installed. */
export function jsdomFragment(html = ""): DocumentFragment {
  if (!sharedFragmentDoc) {
    sharedFragmentDoc = createJsdom().window.document as unknown as Document;
  }
  const template = sharedFragmentDoc.createElement("template");
  template.innerHTML = html;
  return template.content;
}

/** The page's globals that libraries read, taken from the jsdom window. */
const OVERRIDE = [
  "window",
  "self",
  "document",
  "navigator",
  "location",
  "localStorage",
  "sessionStorage",
  "Event",
  "EventTarget",
  "CustomEvent",
  "UIEvent",
  "FocusEvent",
  "KeyboardEvent",
  "MouseEvent",
  "PointerEvent",
  "InputEvent",
  "getComputedStyle",
  "requestAnimationFrame",
  "cancelAnimationFrame",
];

export function installJsdom(): { window: Window; document: Document; container: HTMLElement } {
  // Node's `MessageEvent` (what its `BroadcastChannel` dispatches) is made on first use, over the `Event` it finds
  // then: made before the page's `Event` is jsdom's, it stays Node's own, and a channel's message still dispatches.
  void globalThis.MessageEvent;
  const dom = createJsdom("<!doctype html><html><head></head><body></body></html>", {
    pretendToBeVisual: true,
    url: "http://localhost/",
  });
  const win = dom.window as unknown as Window & Record<string, unknown>;
  // No media queries in jsdom: every query is false, as on a desktop with a fine pointer.
  win.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    addListener: () => undefined,
    removeListener: () => undefined,
    dispatchEvent: () => false,
  })) as unknown as Window["matchMedia"];
  (win.HTMLElement as unknown as { prototype: Record<string, unknown> }).prototype.scrollIntoView = () => undefined;

  const g = globalThis as Record<string, unknown>;
  const define = (key: string) =>
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value: win[key] });
  for (const key of Object.getOwnPropertyNames(win)) {
    if (key in g || key.startsWith("_")) continue;
    define(key);
  }
  for (const key of OVERRIDE) define(key);
  // `features/landing/route.ts` subscribes to `popstate` through the bare
  // global functions, as a browser allows; bind them to the jsdom window.
  g.addEventListener = win.addEventListener.bind(win);
  g.removeEventListener = win.removeEventListener.bind(win);
  g.IS_REACT_ACT_ENVIRONMENT = true;

  const container = win.document.createElement("div");
  win.document.body.appendChild(container);
  return { window: win, document: win.document, container };
}
