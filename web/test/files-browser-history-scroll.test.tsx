// FilesBrowser regressions: initial directory resolution replaces the empty
// history slot instead of leaving `path: undefined` behind the Back button,
// closing a file preview restores the narrow-screen list scroll position, and
// row keys are scoped to the directory so identically named files do not reuse
// DOM nodes across directories.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest, flush } from "./live-harness.js";

// Report a fixed 400px viewport for the virtualized file list container.
class FileListResizeObserver {
  constructor(private readonly cb: ResizeObserverCallback) {}
  observe(target: Element) {
    const rect = { x: 0, y: 0, top: 0, left: 0, right: 360, bottom: 400, width: 360, height: 400, toJSON() {} } as DOMRectReadOnly;
    this.cb(
      [{ target, contentRect: rect, borderBoxSize: [{ blockSize: 400, inlineSize: 360 }], contentBoxSize: [{ blockSize: 400, inlineSize: 360 }], devicePixelContentBoxSize: [] } as unknown as ResizeObserverEntry],
      this as unknown as ResizeObserver,
    );
  }
  unobserve() {}
  disconnect() {}
}

const harness = await bootLiveTest({ act: true, localStorage: true, queryBody: true });
(globalThis as Record<string, unknown>).ResizeObserver = FileListResizeObserver;
(window as unknown as Record<string, unknown>).ResizeObserver = FileListResizeObserver;
window.HTMLElement.prototype.scrollTo = function (x?: number | ScrollToOptions, y?: number) {
  const next = typeof x === "number" ? (y ?? 0) : (x?.top ?? 0);
  if (this.scrollTop !== next) {
    this.scrollTop = next;
    this.dispatchEvent(new window.Event("scroll"));
  }
};

const { act } = await import("react");
const { FilesBrowser } = await import("../src/features/files/files-view.js");
type FilesLocation = import("../src/features/files/files-model.js").FilesLocation;
type Transport = import("../src/lib/transport/index.js").Transport;

const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));

function makeEntries(count: number, prefix = "file") {
  return Array.from({ length: count }, (_, i) => ({
    name: `${prefix}-${String(i).padStart(3, "0")}.txt`,
    kind: "file" as const,
    sizeBytes: 128,
    mtime: "2026-12-01T00:00:00Z",
  }));
}

function makeTransport(dirs: Record<string, { path: string; parent: string | null; entries: Array<{ name: string; kind: "file" | "dir"; sizeBytes: number; mtime: string }> }>): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/settings") {
        return Response.json({ homeDir: "/home/demo" });
      }
      if (url.pathname === "/api/fs/list") {
        const reqPath = url.searchParams.get("path") ?? "~";
        const match = dirs[reqPath] ?? dirs["~"];
        if (!match) return Response.json({ error: "not found" }, { status: 404 });
        return Response.json(match);
      }
      if (url.pathname === "/api/fs/read") {
        const file = url.searchParams.get("path") ?? "";
        return Response.json({ path: file, sizeBytes: 12, mtime: null, binary: false, truncated: false, content: `contents of ${file}` });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
}

test("FilesBrowser replaces the initial undefined path slot so Back stays disabled until a real navigation", async (t) => {
  localStorage.clear();
  harness.openLocalMachine(
    makeTransport({
      "~": {
        path: "/home/demo",
        parent: "/home",
        entries: [{ name: "docs", kind: "dir", sizeBytes: 0, mtime: "2026-12-01T00:00:00Z" }],
      },
      "/home/demo": {
        path: "/home/demo",
        parent: "/home",
        entries: [{ name: "docs", kind: "dir", sizeBytes: 0, mtime: "2026-12-01T00:00:00Z" }],
      },
      "/home/demo/docs": {
        path: "/home/demo/docs",
        parent: "/home/demo",
        entries: [{ name: "guide.md", kind: "file", sizeBytes: 42, mtime: "2026-12-01T00:00:00Z" }],
      },
    }),
  );

  let currentLoc: FilesLocation = {};
  function Host() {
    const [loc, setLoc] = React.useState<FilesLocation>({});
    currentLoc = loc;
    return <FilesBrowser location={loc} onNavigate={(next) => setLoc(next)} />;
  }

  const { LOCAL } = await import("../src/lib/machines/key.js");
  const { mq } = await import("../src/lib/machines/query.js");
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Host />, {
      withRouter: false,
      seed: (qc) => {
        qc.setQueryData(mq(LOCAL, "fs-list", "/dir-a"), {
          path: "/dir-a",
          parent: "/",
          entries: [{ name: "README.md", kind: "file", sizeBytes: 10, mtime: "2026-12-01T00:00:00Z" }],
        });
        qc.setQueryData(mq(LOCAL, "fs-list", "/dir-b"), {
          path: "/dir-b",
          parent: "/",
          entries: [{ name: "README.md", kind: "file", sizeBytes: 20, mtime: "2026-12-01T00:00:00Z" }],
        });
      },
    });
  });
  t.after(() => page.unmount());

  await until("initial directory resolved", () => currentLoc.path === "/home/demo");
  await act(async () => void (await flush(30)));

  const backBtn = () => document.querySelector<HTMLButtonElement>('button[aria-label="back"]')!;
  assert.equal(backBtn().disabled, true, "Back must stay disabled right after initial directory normalization");

  // Navigate into a subfolder -> Back becomes enabled and steps back to /home/demo cleanly
  const docsBtn = [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.title === "docs");
  assert.ok(docsBtn, "subfolder entry rendered");
  await act(async () => void click(docsBtn));
  await until("navigated into subfolder", () => currentLoc.path === "/home/demo/docs");
  assert.equal(backBtn().disabled, false, "Back enabled after entering subfolder");

  await act(async () => void click(backBtn()));
  await until("returned to /home/demo", () => currentLoc.path === "/home/demo");
  assert.equal(backBtn().disabled, true, "Back disabled again at initial directory");
});

test("FilesBrowser restores list scroll position after returning from a narrow-screen file preview", async (t) => {
  localStorage.clear();
  const many = makeEntries(80, "item");
  harness.openLocalMachine(
    makeTransport({
      "/home/demo": { path: "/home/demo", parent: "/home", entries: many },
    }),
  );

  let currentLoc: FilesLocation = { path: "/home/demo" };
  function Host() {
    const [loc, setLoc] = React.useState<FilesLocation>({ path: "/home/demo" });
    currentLoc = loc;
    return <FilesBrowser location={loc} onNavigate={(next) => setLoc(next)} />;
  }

  const { LOCAL } = await import("../src/lib/machines/key.js");
  const { mq } = await import("../src/lib/machines/query.js");
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Host />, {
      withRouter: false,
      seed: (qc) => {
        qc.setQueryData(mq(LOCAL, "fs-list", "/dir-a"), {
          path: "/dir-a",
          parent: "/",
          entries: [{ name: "README.md", kind: "file", sizeBytes: 10, mtime: "2026-12-01T00:00:00Z" }],
        });
        qc.setQueryData(mq(LOCAL, "fs-list", "/dir-b"), {
          path: "/dir-b",
          parent: "/",
          entries: [{ name: "README.md", kind: "file", sizeBytes: 20, mtime: "2026-12-01T00:00:00Z" }],
        });
      },
    });
  });
  t.after(() => page.unmount());

  const listEl = () => document.querySelector<HTMLDivElement>('[aria-label="file list"]')!;
  await until("entries loaded", () => listEl().querySelectorAll("button[title^='item-']").length > 0);

  // Give the list a real clientHeight and scroll down to row ~30 (scrollTop = 1200)
  Object.defineProperty(listEl(), "clientHeight", { configurable: true, value: 400 });
  await act(async () => {
    listEl().scrollTop = 1200;
    listEl().dispatchEvent(new window.Event("scroll"));
    await flush(30);
  });

  const targetRow = [...listEl().querySelectorAll<HTMLButtonElement>("button")].find((b) => b.title === "item-030.txt");
  assert.ok(targetRow, "item-030.txt is visible at scrollTop=1200");

  // Open preview, then simulate narrow-screen `.has-preview > .files-list { display: none; }` zeroing scrollTop
  await act(async () => void click(targetRow));
  await until("preview opened", () => currentLoc.file === "/home/demo/item-030.txt");
  await act(async () => {
    listEl().scrollTop = 0;
    listEl().dispatchEvent(new window.Event("scroll"));
    await flush(30);
  });

  // Close preview and verify scroll position is restored
  const closePreviewBtn = [...document.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.title === "back to file list" || b.getAttribute("aria-label") === "back to file list",
  );
  assert.ok(closePreviewBtn, "back to file list button rendered in preview");
  await act(async () => void click(closePreviewBtn));
  await until("preview closed", () => currentLoc.file === undefined);
  await act(async () => void (await flush(30)));

  assert.equal(listEl().scrollTop, 1200, "scrollTop is restored after closing preview");
  const visibleTitles = [...listEl().querySelectorAll<HTMLButtonElement>("button")].map((b) => b.title).filter(Boolean);
  assert.ok(visibleTitles.includes("item-030.txt"), `virtualized row around restored scrollTop is rendered (got: ${visibleTitles.slice(0, 8).join(",")})`);
});

test("FilesBrowser virtualizer keys include directory path so same-named files across directories do not reuse row nodes", async (t) => {
  localStorage.clear();
  harness.openLocalMachine(
    makeTransport({
      "/dir-a": {
        path: "/dir-a",
        parent: "/",
        entries: [{ name: "README.md", kind: "file", sizeBytes: 10, mtime: "2026-12-01T00:00:00Z" }],
      },
      "/dir-b": {
        path: "/dir-b",
        parent: "/",
        entries: [{ name: "README.md", kind: "file", sizeBytes: 20, mtime: "2026-12-01T00:00:00Z" }],
      },
    }),
  );

  let setLoc!: (next: FilesLocation) => void;
  function Host() {
    const [loc, _setLoc] = React.useState<FilesLocation>({ path: "/dir-a" });
    setLoc = _setLoc;
    return <FilesBrowser location={loc} onNavigate={_setLoc} />;
  }

  const { LOCAL } = await import("../src/lib/machines/key.js");
  const { mq } = await import("../src/lib/machines/query.js");
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Host />, {
      withRouter: false,
      seed: (qc) => {
        qc.setQueryData(mq(LOCAL, "fs-list", "/dir-a"), {
          path: "/dir-a",
          parent: "/",
          entries: [{ name: "README.md", kind: "file", sizeBytes: 10, mtime: "2026-12-01T00:00:00Z" }],
        });
        qc.setQueryData(mq(LOCAL, "fs-list", "/dir-b"), {
          path: "/dir-b",
          parent: "/",
          entries: [{ name: "README.md", kind: "file", sizeBytes: 20, mtime: "2026-12-01T00:00:00Z" }],
        });
      },
    });
  });
  t.after(() => page.unmount());

  await until("README.md in /dir-a rendered", () => document.querySelector('button[title="README.md"]') !== null);
  const firstNode = document.querySelector('button[title="README.md"]')!.closest("[style*='translateY']")!;
  assert.ok(firstNode, "first virtualized row wrapper exists");

  await act(async () => {
    setLoc({ path: "/dir-b" });
    await flush(40);
  });
  await until("dir-b size 20 B rendered", () => document.body.textContent?.includes("20 B") ?? false);

  const secondNode = document.querySelector('button[title="README.md"]')!.closest("[style*='translateY']")!;
  assert.notEqual(secondNode, firstNode, "navigating to another directory with the same filename must mount a fresh row key");
});

test("FilesBrowser does not leave replaceRef stuck when a replace navigation targets the current location", async (t) => {
  const { safeLocalStorage } = await import("../src/lib/storage.js");
  const { writeLastFilesDir } = await import("../src/features/files/files-prefs.js");
  const { LOCAL } = await import("../src/lib/machines/key.js");
  const store = safeLocalStorage();
  store?.clear();
  writeLastFilesDir(store, LOCAL, "~");

  harness.openLocalMachine({
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/settings") return Response.json({ homeDir: "/home/demo" });
      if (url.pathname === "/api/fs/list") {
        const reqPath = url.searchParams.get("path") ?? "~";
        if (reqPath === "~") return Response.json({ error: "unreadable home" }, { status: 404 });
        if (reqPath === "/home/demo/work") {
          return Response.json({ path: "/home/demo/work", parent: "/home/demo", entries: [] });
        }
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  });

  let setLoc!: (next: FilesLocation) => void;
  function Host() {
    const [loc, _setLoc] = React.useState<FilesLocation>({});
    setLoc = _setLoc;
    return <FilesBrowser location={loc} onNavigate={_setLoc} />;
  }

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Host />, { withRouter: false });
  });
  t.after(() => page.unmount());

  // Restored "~" fails to list -> shouldAbandonRestoredDir calls go({ path: "~" }, true) on the same location.
  await until("error rendered for ~", () => (document.body.textContent ?? "").includes("unreadable home"));
  await act(async () => void (await flush(30)));

  const backBtn = () => document.querySelector<HTMLButtonElement>('button[aria-label="back"]')!;
  assert.equal(backBtn().disabled, true, "Back starts disabled at ~");

  // Next normal navigation (e.g. via external location update) must push onto history rather than replace.
  await act(async () => {
    setLoc({ path: "/home/demo/work" });
    await flush(40);
  });
  assert.equal(backBtn().disabled, false, "normal navigation after same-location replace must enable Back");
});
