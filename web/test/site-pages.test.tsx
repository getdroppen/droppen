// The site host's pages before their own script is in (`src/site`): what the
// script in their head works out must be what the page itself works out later,
// where the one says again what the other has (`language.ts`, `arrive.ts`).
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, mock } from "node:test";
import { installJsdom } from "./jsdom.js";
import { makeI18n } from "./render.js";

const { window, document, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});
const stub = (name: string, value: unknown) => Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { resolveLanguage, storedLanguagePref } = await import("../src/i18n/index.js");
const { DOWNLOAD_OSES } = await import("../src/features/landing/get-droppen.js");
const { default: DownloadPage } = await import("../src/features/landing/download.js");
const { arrive, sectionOfAddress } = await import("../src/site/arrive.js");
const { HOLD_LIMIT_MS, holdPage } = await import("../src/site/hold.js");
const { readerLanguage } = await import("../src/site/language.js");
const { forget, HOLD_ATTR } = await import("../src/site/reader.js");

test("the head's script and the page agree on the reader's language", () => {
  const browser = globalThis.navigator;
  try {
    for (const languages of [["en-US"], ["fr-FR"], ["fr-FR", "zh-HK", "en"], ["ja-JP", "en"], ["zh-CN"], ["zh-Hant"], ["zh"], ["de", "en-GB", "ja"], []]) {
      stub("navigator", { languages, language: languages[0] ?? "", userAgent: "node" });
      for (const stored of [null, "auto", "en", "ja", "zh-CN", "zh-TW", "fr"]) {
        if (stored === null) localStorage.removeItem("rh.lang");
        else localStorage.setItem("rh.lang", stored);
        assert.equal(readerLanguage(), resolveLanguage(storedLanguagePref()), `${JSON.stringify(languages)}, ${stored}`);
      }
    }
  } finally {
    stub("navigator", browser);
    localStorage.removeItem("rh.lang");
  }
});

const scrolls: string[] = [];
HTMLElement.prototype.scrollIntoView = function () {
  if (this.id) scrolls.push(this.id);
};
Object.defineProperty(document, "fonts", { configurable: true, value: { ready: Promise.resolve() } });
const wait = (ms = 30) => new Promise((resolve) => setTimeout(resolve, ms));

test("the head's script opens the download page at the section the page itself goes to", async () => {
  const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } }, keySeparator: false, nsSeparator: false });
  for (const address of ["", "#manage", "#uninstall", "?os=other", ...DOWNLOAD_OSES.map((os) => `?os=${os}`), "?os=linux#manage"]) {
    window.history.replaceState(null, "", `/download${address}`);
    scrolls.length = 0;
    const root = createRoot(container);
    await act(async () => root.render(<I18nextProvider i18n={i18n}><DownloadPage /></I18nextProvider>));
    await act(() => wait() as Promise<void>);
    const own = sectionOfAddress(window.location);
    assert.deepEqual([...new Set(scrolls)], own ? [own] : [], `/download${address}`);
    if (own) assert.ok(document.getElementById(own), `#${own} is there`);
    await act(async () => root.unmount());
  }
  assert.equal(sectionOfAddress({ pathname: "/pricing", search: "?os=linux", hash: "" }), "", "another page has no such address");
});

test("the page opens at its section once its stylesheet is in, unless the reader has moved it", async () => {
  const open = async (move: boolean) => {
    scrolls.length = 0;
    delete window.pageMoved;
    window.history.replaceState(null, "", "/download#manage");
    container.innerHTML = '<section id="manage"></section>';
    const sheet = Object.assign(document.createElement("link"), { rel: "stylesheet" });
    document.head.append(sheet);
    let ready = 0;
    arrive(() => ready++);
    document.dispatchEvent(new window.Event("readystatechange"));
    await wait(5);
    assert.deepEqual([scrolls.length, ready], [0, 0], "nothing before the stylesheet: it says what scrolls");
    if (move) window.dispatchEvent(new window.Event("wheel"));
    sheet.dispatchEvent(new window.Event("load"));
    await wait(5);
    assert.equal(ready, 1);
    sheet.remove();
  };
  await open(false);
  assert.deepEqual([...new Set(scrolls)], ["manage"]);

  await open(true);
  assert.deepEqual(scrolls, []);
  // The browser goes to the fragment by itself when the page has loaded: the section is not there under that name then.
  window.dispatchEvent(new window.Event("DOMContentLoaded"));
  assert.equal(document.getElementById("manage"), null);
  window.dispatchEvent(new window.Event("load"));
  await wait(5);
  assert.ok(document.getElementById("manage"), "and is again after it");
});

test("a stylesheet that has failed before the page asks about it does not keep the page, nor does it lose its own listeners", async () => {
  const open = async (end: () => void) => {
    window.history.replaceState(null, "", "/download#manage");
    container.innerHTML = '<section id="manage"></section>';
    let said = 0;
    const sheet = Object.assign(document.createElement("link"), { rel: "stylesheet", onload: () => said++ });
    document.head.append(sheet);
    let ready = 0;
    arrive(() => ready++);
    document.dispatchEvent(new window.Event("readystatechange"));
    await wait(5);
    assert.equal(ready, 0);
    end();
    await wait(5);
    assert.equal(ready, 1);
    sheet.dispatchEvent(new window.Event("load"));
    assert.equal(said, 1, "the stylesheet's own listener is still there");
    sheet.remove();
  };
  await open(() => window.dispatchEvent(new window.Event("load")));

  const { setTimeout: real } = globalThis;
  let limit: (() => void) | undefined;
  globalThis.setTimeout = ((run: () => void, ms: number) => (ms === HOLD_LIMIT_MS ? void (limit = run) : real(run, ms))) as typeof setTimeout;
  try {
    await open(() => limit!());
  } finally {
    globalThis.setTimeout = real;
  }
});

test("a page kept unseen shows as it came when a script fails or takes too long, and stays the page's own once it has it", () => {
  const html = document.documentElement;
  const image = document.body.appendChild(document.createElement("img"));
  const script = document.body.appendChild(document.createElement("script"));
  const foreign = document.body.appendChild(document.createElement("script"));
  foreign.src = "moz-extension://abcdef/inject.js";
  const held = () => [html.hasAttribute(HOLD_ATTR), document.title];
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    const start = () => {
      document.title = "Download Droppen";
      const show = holdPage("Droppen");
      assert.deepEqual(held(), [true, "Droppen"]);
      return show;
    };
    const theirs = "chrome-extension://abcdef/content.js";
    const thrown = (filename: string) => window.dispatchEvent(new window.ErrorEvent("error", { filename }));
    const refused = (reason: unknown) => window.dispatchEvent(Object.assign(new window.Event("unhandledrejection"), { reason }));
    const harmless = [
      ["a picture that did not load", () => image.dispatchEvent(new window.Event("error"))],
      ["an extension's script that did not load", () => foreign.dispatchEvent(new window.Event("error"))],
      ["an error in an extension", () => thrown(theirs)],
      ["a rejection in an extension", () => refused({ stack: `Error: no\n    at run (${theirs}:1:2)\n    at https://www.droppen.app/assets/site-1.js:3:4` })],
    ] as const;
    for (const [what, fail] of [
      ["an error nobody caught", () => thrown("https://www.droppen.app/assets/site-1.js")],
      ["an error from nowhere", () => thrown("")],
      ["a rejection nobody caught", () => refused({ stack: `Error: no\n    at https://www.droppen.app/assets/site-1.js:3:4\n    at run (${theirs}:1:2)` })],
      ["a rejection with no error", () => refused(undefined)],
      ["a script that did not load", () => script.dispatchEvent(new window.Event("error"))],
    ] as const) {
      start();
      for (const [what, pass] of harmless) {
        pass();
        assert.deepEqual(held(), [true, "Droppen"], what);
      }
      fail();
      assert.deepEqual(held(), [false, "Download Droppen"], what);
      mock.timers.tick(HOLD_LIMIT_MS);
    }

    start();
    mock.timers.tick(HOLD_LIMIT_MS - 1);
    assert.deepEqual(held(), [true, "Droppen"]);
    mock.timers.tick(1);
    assert.deepEqual(held(), [false, "Download Droppen"], "too long");

    const show = start();
    forget(html);
    document.title = "下载 Droppen";
    show();
    mock.timers.tick(HOLD_LIMIT_MS);
    window.dispatchEvent(new window.Event("error"));
    assert.deepEqual(held(), [false, "下载 Droppen"], "the page's script has it");
  } finally {
    mock.timers.reset();
    image.remove();
    script.remove();
    foreign.remove();
  }
});
