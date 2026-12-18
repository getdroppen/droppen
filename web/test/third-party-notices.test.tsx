// The web app's third-party notices (`build/third-party-notices.mjs`): every
// build writes `THIRD_PARTY_NOTICES.txt` beside `index.html`, and every public
// page's footer links it.
//
// What these pin: the allow-list takes permissive licences (and MPL-2.0) and
// refuses copyleft ones, alone or ANDed in; what a build renders is mapped to
// the packages it came from (code, CSS proxies, CSS banners, assets), the
// bundler's helpers to vite, and the app's own code to nothing; every package
// is listed with its licence files in full, sorted, and one without a licence
// or with a refused one fails the build; the footer links the file the build
// writes and the source, in every language.
import * as React from "react";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { collect, evaluate, failureText, NOTICES_FILE, recorder, render, workerNoticeProblem } from "../build/third-party-notices.mjs";
import { landingBundles } from "../src/features/landing/copy.js";
import { NOTICES_PATH, PublicFooter, SOURCE_URL } from "../src/features/landing/page-kit.js";
import { makeI18n } from "./render.js";

test("a diagram-worker asset without recorded modules fails the notices build", () => {
  const worker = {
    "assets/diagram-worker-abc.js": {
      type: "asset",
      fileName: "assets/diagram-worker-abc.js",
      originalFileNames: [],
    },
  } as never;
  assert.match(workerNoticeProblem(worker, new Set()) ?? "", /diagram worker/);
  assert.equal(workerNoticeProblem(worker, new Set(["/web/node_modules/pele/dist/esm/core.js"])), null);
  assert.equal(workerNoticeProblem({ "assets/app.js": { type: "chunk", fileName: "assets/app.js" } } as never, new Set()), null);
});

test("the allow-list: permissive licences and MPL-2.0, never a copyleft one", () => {
  for (const ok of ["MIT", "(MIT OR Apache-2.0)", "Apache-2.0 WITH LLVM-exception", "MPL-2.0", "MIT OR GPL-3.0-only", "BSD-3-Clause AND ISC"])
    assert.equal(evaluate(ok).ok, true, ok);
  for (const no of ["GPL-3.0-only", "AGPL-3.0-only", "MIT AND GPL-2.0-only", "LGPL-2.1-or-later", "SSPL-1.0"]) assert.equal(evaluate(no).ok, false, no);
  assert.deepEqual(evaluate("(MIT OR CC0-1.0) AND Zlib").ids, ["MIT", "CC0-1.0", "Zlib"]);
});

test("what a build renders is mapped to its packages, listed with their licences in full, and a refused licence fails", () => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "notices-test-")));
  try {
    const web = join(root, "web");
    const pkg = (name: string, json: Record<string, unknown>, files: Record<string, string> = {}) => {
      const dir = join(web, "node_modules", name);
      mkdirSync(dir, { recursive: true });
      writeFileSync(join(dir, "package.json"), JSON.stringify({ name, version: "1.0.0", ...json }));
      for (const [file, text] of Object.entries(files)) writeFileSync(join(dir, file), text);
      return dir;
    };
    mkdirSync(web, { recursive: true });
    writeFileSync(join(web, "package.json"), JSON.stringify({ name: "web" }));
    pkg("vite", { license: "MIT" }, { LICENSE: "vite's licence\n" });
    const zed = pkg("zed", { license: "MIT", repository: { url: "git+https://example.com/zed.git" } }, { LICENSE: "zed's licence" });
    const scoped = pkg("@scope/styles", { license: "ISC" }, { "LICENSE.md": "styles' licence", NOTICE: "styles' notice" });
    const banner = pkg("banner-css", { license: "Apache-2.0" });
    const img = pkg("icons", { license: "CC0-1.0" }, { COPYING: "icons' licence" });
    pkg("unused", { license: "GPL-3.0-only" });

    const seen = recorder();
    seen.record({
      "assets/app.js": {
        type: "chunk",
        modules: {
          [join(web, "src/main.tsx")]: { renderedLength: 10 },
          [join(zed, "dist/index.js")]: { renderedLength: 10 },
          [join(zed, "dist/empty.js")]: { renderedLength: 0 },
          [`${join(scoped, "index.css")}?inline`]: { renderedLength: 0 },
          "\0commonjsHelpers.js": { renderedLength: 10 },
        },
      },
      "assets/app.css": { type: "asset", fileName: "assets/app.css", originalFileNames: [], source: "/*! banner-css v2.1.0 | Apache-2.0 */ a{}" },
      "assets/icon.svg": { type: "asset", fileName: "assets/icon.svg", originalFileNames: [join(img, "icon.svg")], source: "<svg/>" },
    } as never);
    const found = collect(web, seen);
    assert.deepEqual(
      found.entries.map((e) => `${e.label} ${e.license} ${e.texts.map((t) => t.name).join(",")}`),
      ["@scope/styles@1.0.0 ISC LICENSE.md,NOTICE", "banner-css@1.0.0 Apache-2.0 ", "icons@1.0.0 CC0-1.0 COPYING", "vite@1.0.0 MIT LICENSE", "zed@1.0.0 MIT LICENSE"],
    );
    assert.deepEqual(found.helpers, ["commonjsHelpers.js"]);
    assert.equal(failureText(found), null);
    assert.deepEqual(found.withoutText, ["banner-css@1.0.0 (Apache-2.0)"]);

    const text = render(found, ["Intro line."]);
    assert.ok(text.startsWith("npm packages bundled into the web app (5)\n\nIntro line.\nBundler runtime helpers (commonjsHelpers.js) are attributed to vite.\n\n"), text);
    assert.ok(text.includes("zed@1.0.0  MIT\nhttps://example.com/zed.git\n\n[LICENSE]\nzed's licence\n"), text);
    assert.ok(text.includes("(The package ships no licence file. Its package.json declares Apache-2.0.)"), text);
    assert.ok(!text.includes("unused"), "a package the build does not render is not listed");
    assert.match(text, /Self-hosted fonts\nInter {2}SIL OFL 1\.1\nhttps:\/\/github\.com\/rsms\/inter\n\n\[OFL-Inter\.txt\]\nCopyright 2016 The Inter Project Authors/);
    assert.match(text, /\nJetBrains Mono {2}SIL OFL 1\.1\n[^\n]+\n\n\[OFL-JetBrainsMono\.txt\]\nCopyright 2020 The JetBrains Mono Project Authors/);
    assert.match(text, /\nIBM Plex Sans SC {2}SIL OFL 1\.1\n[^\n]+\n\n\[OFL-IBMPlex\.txt\]\nCopyright © 2017 IBM Corp/);
    assert.equal(text.match(/SIL OPEN FONT LICENSE Version 1\.1/g)?.length, 3, "each font's OFL text follows in full");

    // A package with a refused licence, or with none, fails.
    const bad = pkg("copyleft", { license: "GPL-3.0-only" });
    const none = pkg("nameless", {});
    seen.record({ "assets/more.js": { type: "chunk", modules: { [join(bad, "a.js")]: { renderedLength: 1 }, [join(none, "a.js")]: { renderedLength: 1 } } } } as never);
    const failed = failureText(collect(web, seen));
    assert.match(failed ?? "", /2 npm package\(s\) bundled into the web app fail the licence check/);
    assert.match(failed ?? "", /copyleft@1\.0\.0: GPL-3\.0-only is not on the allow-list/);
    assert.match(failed ?? "", /nameless@1\.0\.0: no licence declared/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("a package that declares no licence passes only as clarified: that version, that licence file, byte for byte", () => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "notices-clarify-")));
  try {
    const web = join(root, "web");
    const dir = join(web, "node_modules", "quiet");
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(web, "package.json"), JSON.stringify({ name: "web" }));
    writeFileSync(join(dir, "package.json"), JSON.stringify({ name: "quiet", version: "2.1.0" }));
    const text = "The MIT License (MIT)\n\nquiet's licence\n";
    writeFileSync(join(dir, "license"), text);
    const seen = recorder();
    seen.record({ "assets/app.js": { type: "chunk", modules: { [join(dir, "index.js")]: { renderedLength: 1 } } } } as never);
    const sha256 = createHash("sha256").update(text).digest("hex");

    const found = collect(web, seen, new Map([["quiet@2.1.0", { license: "MIT", file: "license", sha256 }]]));
    assert.equal(failureText(found), null);
    assert.deepEqual(found.entries.map((e) => `${e.label} ${e.license}`), ["quiet@2.1.0 MIT"]);
    assert.ok(render(found, []).includes("quiet@2.1.0  MIT\n(Its package.json declares no licence; MIT is what its license file says.)\n"));

    for (const clarified of [
      new Map([["quiet@2.1.1", { license: "MIT", file: "license", sha256 }]]),
      new Map([["quiet@2.1.0", { license: "MIT", file: "license", sha256: "0".repeat(64) }]]),
      new Map([["quiet@2.1.0", { license: "MIT", file: "LICENSE.md", sha256 }]]),
    ]) {
      assert.match(failureText(collect(web, seen, clarified)) ?? "", /quiet@2\.1\.0: no licence declared/, JSON.stringify([...clarified]));
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("every public page's footer links the notices the build writes and the source, in every language", () => {
  assert.equal(NOTICES_PATH, `/${NOTICES_FILE}`);
  assert.equal(SOURCE_URL, "https://github.com/getdroppen/droppen");
  const i18n = makeI18n({
    lng: "en",
    resources: {
      en: { translation: {} },
      "zh-CN": { translation: landingBundles["zh-CN"] },
      "zh-TW": { translation: landingBundles["zh-TW"] },
      ja: { translation: landingBundles.ja }
    },
    keySeparator: false,
    nsSeparator: false
  });
  const words = {
    en: ["Third-party notices", "Client source code"],
    "zh-CN": ["第三方软件声明", "客户端源代码"],
    "zh-TW": ["第三方軟體聲明", "客戶端原始碼"],
    ja: ["サードパーティ通知", "クライアントのソースコード"],
  };
  for (const [lng, [label, source]] of Object.entries(words)) {
    void i18n.changeLanguage(lng);
    const html = renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <PublicFooter />
      </I18nextProvider>,
    );
    assert.match(html, new RegExp(`<a href="/THIRD_PARTY_NOTICES\\.txt"[^>]*data-testid="footer-licences"[^>]*>${label}</a>`), lng);
    assert.match(html, new RegExp(`<a href="https://github\\.com/getdroppen/droppen"[^>]*data-testid="footer-source"[^>]*>${source}</a>`), lng);
  }
});
