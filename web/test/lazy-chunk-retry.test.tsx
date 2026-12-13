// Retry recovery for LazyChunk when Vite's CSS preload fails: Vite marks the
// stylesheet URL as seen before the request finishes, so retrying without
// replacing the failed <link> would skip loading xterm.css.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

let reloadCalls = 0;
(globalThis as { location?: unknown }).location = {
  protocol: "http:",
  origin: "http://localhost",
  href: "http://localhost/sessions",
  pathname: "/sessions",
  search: "",
  hash: "",
  reload: () => {
    reloadCalls += 1;
  },
};

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("../src/i18n/index.js");
const { LazyChunk, failedStylesheetHref } = await import("../src/components/lazy-boundary.js");

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
const container = document.body.appendChild(document.createElement("div"));

const origConsoleError = console.error;
afterEach(async () => {
  console.error = origConsoleError;
  await act(async () => root?.unmount());
  root = null;
  document.head.innerHTML = "";
  reloadCalls = 0;
});

async function render(node: React.ReactNode): Promise<void> {
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>));
}

const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 20)));

function buttonByText(label: string): HTMLButtonElement | undefined {
  return [...container.querySelectorAll("button")].find((btn) => btn.textContent?.trim() === label);
}

async function click(el: HTMLElement | undefined): Promise<void> {
  assert.ok(el, "expected button to be rendered");
  await act(async () => {
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });
}

test("failedStylesheetHref accepts only same-origin CSS preload errors", () => {
  assert.equal(
    failedStylesheetHref(new Error("Unable to preload CSS for /assets/vendor-xterm-6GBZ9nXN.css")),
    "/assets/vendor-xterm-6GBZ9nXN.css",
  );
  assert.equal(
    failedStylesheetHref(new Error("Unable to preload CSS for http://localhost/assets/vendor-xterm-6GBZ9nXN.css")),
    "http://localhost/assets/vendor-xterm-6GBZ9nXN.css",
  );
  assert.equal(failedStylesheetHref(new Error("Unable to preload CSS for https://evil.example/a.css")), null);
  assert.equal(failedStylesheetHref(new Error("Unable to preload CSS for /assets/not-a-stylesheet.js")), null);
  assert.equal(failedStylesheetHref(new TypeError("Failed to fetch dynamically imported module")), null);
});

test("retrying after a CSS preload failure replaces the failed stylesheet link and renders the terminal", async () => {
  // React logs caught error-boundary exceptions to console.error in dev/test.
  console.error = () => undefined;
  await i18n.changeLanguage("en");

  const cssHref = "/assets/vendor-xterm-6GBZ9nXN.css";
  const viteSeen = new Set<string>();
  let loadCalls = 0;

  // Simulate Vite's `__vitePreload`: marks `cssHref` as seen on the first
  // attempt and appends a stylesheet `<link>` that fails; subsequent calls
  // skip CSS preload because `cssHref` is already in `viteSeen`.
  const load = async () => {
    loadCalls += 1;
    if (!viteSeen.has(cssHref)) {
      viteSeen.add(cssHref);
      const initialLink = document.createElement("link");
      initialLink.rel = "stylesheet";
      initialLink.crossOrigin = "";
      initialLink.href = cssHref;
      // Chromium and WebKit still attach a non-null empty stylesheet object to
      // a failed `<link rel="stylesheet">`; mirror that so retry cannot rely on
      // `existing.sheet === null`.
      Object.defineProperty(initialLink, "sheet", { configurable: true, value: { cssRules: [] } });
      document.head.appendChild(initialLink);
      throw new Error(`Unable to preload CSS for ${cssHref}`);
    }
    return {
      default: function FakeTerminal({ id }: { id: string }) {
        return <div data-testid="loaded-terminal">{`terminal:${id}`}</div>;
      },
    };
  };

  await render(<LazyChunk load={load} errorLabel="the terminal could not be loaded" props={{ id: "term-1" }} />);
  await settle();

  assert.equal(loadCalls, 1);
  assert.match(container.textContent ?? "", /the terminal could not be loaded/);
  const initialLinks = [...document.head.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')];
  assert.equal(initialLinks.length, 1);
  const failedLink = initialLinks[0]!;
  assert.equal(failedLink.getAttribute("href"), cssHref);

  // Intercept newly appended stylesheet `<link>` elements so we can drive
  // network failure first and recovery second.
  let nextLinkOutcome: "error" | "load" = "error";
  const reloadedLinks: HTMLLinkElement[] = [];
  const origAppend = document.head.appendChild.bind(document.head);
  document.head.appendChild = ((node: Node) => {
    const out = origAppend(node);
    if (node instanceof window.HTMLLinkElement && node.rel === "stylesheet") {
      reloadedLinks.push(node);
      const outcome = nextLinkOutcome;
      if (outcome === "error") {
        Object.defineProperty(node, "sheet", { configurable: true, value: { cssRules: [] } });
      }
      queueMicrotask(() => node.dispatchEvent(new window.Event(outcome)));
    }
    return out;
  }) as typeof document.head.appendChild;

  try {
    // First retry while still offline: stylesheet fails again, error stays visible.
    await click(buttonByText("retry"));
    await settle();
    assert.equal(reloadedLinks.length, 1, "first retry must append a fresh stylesheet link");
    assert.equal(loadCalls, 1, "loader must not resolve before the stylesheet reloads");
    assert.match(container.textContent ?? "", /the terminal could not be loaded/);

    // Network recovers: second retry reloads the stylesheet and mounts the terminal.
    nextLinkOutcome = "load";
    await click(buttonByText("retry"));
    await settle();

    assert.equal(reloadedLinks.length, 2, "second retry must append a replacement stylesheet link");
    assert.equal(failedLink.isConnected, false, "the initial failed stylesheet link must be removed");
    const activeLinks = [...document.head.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')];
    assert.equal(activeLinks.length, 1, "exactly one replacement stylesheet link must remain in head");
    assert.equal(activeLinks[0], reloadedLinks[1]);
    assert.equal(activeLinks[0]!.getAttribute("href"), cssHref);
    assert.equal(loadCalls, 2, "loader must run after stylesheet recovery");
    assert.equal(container.querySelector('[data-testid="loaded-terminal"]')?.textContent, "terminal:term-1");
  } finally {
    document.head.appendChild = origAppend;
  }
});

test("unrecoverable load failure keeps retry working and reload button calls location.reload", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");

  let loadCalls = 0;
  const load = async () => {
    loadCalls += 1;
    throw new TypeError("Failed to fetch dynamically imported module: /assets/vendor-xterm-old.js");
  };

  await render(<LazyChunk load={load} errorLabel="the terminal could not be loaded" props={{ id: "term-2" }} />);
  await settle();

  assert.equal(loadCalls, 1);
  assert.match(container.textContent ?? "", /the terminal could not be loaded/);

  await click(buttonByText("retry"));
  await settle();
  assert.equal(loadCalls, 2, "retry re-invokes the dynamic import");
  assert.match(container.textContent ?? "", /the terminal could not be loaded/);

  assert.equal(reloadCalls, 0);
  await click(buttonByText("reload"));
  assert.equal(reloadCalls, 1, "reload button must invoke location.reload()");
});

test("concurrent LazyChunk retries share one in-flight stylesheet reload and clear it after failure", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");

  const cssHref = "/assets/vendor-xterm-concurrent.css";
  const viteSeen = new Set<string>();
  const load = async () => {
    if (!viteSeen.has(cssHref)) {
      viteSeen.add(cssHref);
      const initialLink = document.createElement("link");
      initialLink.rel = "stylesheet";
      initialLink.crossOrigin = "";
      initialLink.href = cssHref;
      Object.defineProperty(initialLink, "sheet", { configurable: true, value: { cssRules: [] } });
      document.head.appendChild(initialLink);
      throw new Error(`Unable to preload CSS for ${cssHref}`);
    }
    return {
      default: function FakeTerminal({ id }: { id: string }) {
        return <div data-testid={`pane-${id}`}>{`terminal:${id}`}</div>;
      },
    };
  };

  let showSecond = false;
  let setShowSecond!: (v: boolean) => void;
  function DualHost() {
    const [second, setSecond] = React.useState(showSecond);
    setShowSecond = setSecond;
    return (
      <>
        <LazyChunk load={load} errorLabel="the terminal could not be loaded" props={{ id: "a" }} />
        {second && <LazyChunk load={load} errorLabel="the terminal could not be loaded" props={{ id: "b" }} />}
      </>
    );
  }

  await render(<DualHost />);
  await settle();
  assert.match(container.textContent ?? "", /the terminal could not be loaded/);

  const pendingLinks: HTMLLinkElement[] = [];
  const origAppend = document.head.appendChild.bind(document.head);
  document.head.appendChild = ((node: Node) => {
    const out = origAppend(node);
    if (node instanceof window.HTMLLinkElement && node.rel === "stylesheet") {
      pendingLinks.push(node);
    }
    return out;
  }) as typeof document.head.appendChild;

  try {
    // Pane A clicks retry (slow in-flight CSS) while Pane B mounts concurrently.
    await click(buttonByText("retry"));
    await act(async () => {
      showSecond = true;
      setShowSecond(true);
    });
    await settle();

    assert.equal(pendingLinks.length, 1, "concurrent loaders must share one in-flight stylesheet link");
    assert.equal(pendingLinks[0]!.isConnected, true, "in-flight link must not be detached by the second loader");

    // Simulate the shared reload failing: both panes must show the error UI
    // and clear the in-flight entry so a later retry can start a fresh request.
    await act(async () => {
      Object.defineProperty(pendingLinks[0]!, "sheet", { configurable: true, value: { cssRules: [] } });
      pendingLinks[0]!.dispatchEvent(new window.Event("error"));
    });
    await settle();
    const retryButtons = [...container.querySelectorAll("button")].filter((b) => b.textContent?.trim() === "retry");
    assert.equal(retryButtons.length, 2, "both panes must surface retry controls after shared reload fails");

    // Retry both panes concurrently again: a fresh shared link is created and
    // resolving it mounts both terminals.
    await click(retryButtons[0]);
    await click(retryButtons[1]);
    await settle();

    assert.equal(pendingLinks.length, 2, "a fresh shared stylesheet link must start after the failed attempt cleared");
    assert.equal(pendingLinks[1]!.isConnected, true, "second shared link must stay attached while loading");

    await act(async () => {
      pendingLinks[1]!.dispatchEvent(new window.Event("load"));
    });
    await settle();

    assert.equal(container.querySelector('[data-testid="pane-a"]')?.textContent, "terminal:a");
    assert.equal(container.querySelector('[data-testid="pane-b"]')?.textContent, "terminal:b");
  } finally {
    document.head.appendChild = origAppend;
  }
});
