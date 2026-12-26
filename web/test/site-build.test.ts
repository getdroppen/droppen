// The site host's build (`DROPPEN_WEB_ROLE=site`, build/site-build.ts): the
// pieces it is made of. The build itself compares every page it writes with
// the page as drawn for each reader; e2e/preview-tests/site-pages.spec.ts
// opens the result.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, test } from "node:test";
import { fold, type Folding } from "../build/site-fold.js";
import { pageHead, shareCard } from "../build/site-head.js";
import { APP_PATHS, redirectsFile, robotsFile, sitemapFile } from "../build/site-paths.js";
import { ACCOUNT_PATH, DEVICES_PATH } from "../src/features/cloud/devices-route.js";
import { APP_PATH, frontPage, isAuthPath, SIGN_IN_PATH, SIGN_UP_PATH } from "../src/features/landing/route.js";
import { anyReader, dimensions, READER_ATTR, READER_VALUES, type Reader, readerCss, settle, token } from "../src/site/reader.js";
import { createJsdom } from "./jsdom.js";

const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");
const APP = "https://app.example";
const SITE = "https://site.example";
const PAGES = ["/", "/download", "/pricing"];

describe("the addresses of a site host", () => {
  test("every top-level path of the app is sent on to it", () => {
    const routes = [...read("../src/app/router.tsx").matchAll(/^ {2}path: "([^"]+)"/gm)].map((m) => m[1]!);
    assert.ok(routes.includes("sessions") && routes.includes("m/$machine"), "the router's routes, as they are written");
    // A route under a parent repeats one of the parent's paths, or starts with a parameter.
    const top = routes.map((path) => path.split("/")[0]!).filter((name) => name && !name.startsWith("$"));
    const nested = ["new", "claude", "codex", "api"];
    for (const name of new Set(top)) if (!nested.includes(name)) assert.ok((APP_PATHS as readonly string[]).includes(`/${name}`), `/${name} is in APP_PATHS (build/site-paths.ts)`);
    for (const path of [SIGN_IN_PATH, SIGN_UP_PATH, "/verify", APP_PATH, DEVICES_PATH, ACCOUNT_PATH, "/link", "/move"]) assert.ok((APP_PATHS as readonly string[]).includes(path), path);
    assert.ok(APP_PATHS.filter(isAuthPath).length > 0);
    for (const path of APP_PATHS) assert.equal(frontPage(path), null, `${path} is no page of the site`);
  });

  test("_redirects: the app's paths at the same address, a page with a slash after it as the page", () => {
    const lines = redirectsFile(APP, PAGES).trimEnd().split("\n");
    assert.deepEqual(lines.slice(0, 2), ["/download/ /download 200", "/pricing/ /pricing 200"]);
    assert.ok(lines.includes(`/signin ${APP}/signin 302`));
    assert.ok(lines.includes(`/sessions/* ${APP}/sessions/:splat 302`));
    assert.equal(lines.length, 2 + 2 * APP_PATHS.length);
    // What Cloudflare takes of the file, as it counts (`parseRedirects` in wrangler): from the first rule with a `*` or a `:name` on, all are of the kind it takes 100 of.
    const from = lines.findIndex((line) => /[*]|\/:[a-z]/i.test(line.split(" ")[0]!));
    assert.equal(lines.length - from, APP_PATHS.length, "only the rules that need it");
    assert.ok(lines.length - from <= 100 && from <= 2000);
  });

  test("sitemap.xml lists the pages, robots.txt names it and keeps its own rules", () => {
    const sitemap = createJsdom(sitemapFile(SITE, PAGES), { contentType: "application/xml" }).window.document;
    assert.deepEqual([...sitemap.querySelectorAll("url > loc")].map((loc) => loc.textContent), [`${SITE}/`, `${SITE}/download`, `${SITE}/pricing`]);
    const own = read("../public/robots.txt");
    assert.equal(robotsFile(own, SITE), `${own.trimEnd()}\n\nSitemap: ${SITE}/sitemap.xml\n`);
  });
});

describe("a page's head", () => {
  const shell = read("../index.html");
  const of = (html: string) => {
    const { document } = createJsdom(html).window;
    const meta = (key: string) => [...document.querySelectorAll(`meta[name="${key}"], meta[property="${key}"]`)].map((el) => el.getAttribute("content"));
    const shared = [...document.querySelectorAll('meta[property^="og:"], meta[name^="og:"], meta[name^="twitter:"], meta[property^="twitter:"]')].map((el) => el.outerHTML);
    return { title: document.title, meta, shared, canonical: [...document.querySelectorAll("link[rel=canonical]")].map((el) => el.getAttribute("href")) };
  };
  const words = { title: 'A "page" & more', description: "What it's <about>" };

  test("says its own title, description and address, once each", () => {
    const head = of(pageHead(shell, { url: `${SITE}/download`, ...words }));
    assert.equal(head.title, words.title);
    assert.deepEqual(head.canonical, [`${SITE}/download`]);
    assert.deepEqual(head.meta("og:url"), [`${SITE}/download`]);
    assert.deepEqual(head.meta("description"), [words.description]);
    for (const key of ["og:title", "twitter:title"]) assert.deepEqual(head.meta(key), [words.title], key);
    for (const key of ["og:description", "twitter:description"]) assert.deepEqual(head.meta(key), [words.description], key);
    assert.deepEqual(head.meta("robots"), []);
  });

  test("the front page's title and description are those of the shell's share card, which stays as it is", () => {
    const card = shareCard(shell);
    const before = of(shell);
    const head = of(pageHead(shell, { url: before.meta("og:url")[0]!, ...card }));
    assert.deepEqual([head.title, ...head.meta("description")], [before.meta("og:title")[0], before.meta("og:description")[0]]);
    assert.deepEqual(head.shared, before.shared);
    const written = pageHead(shell, { url: `${SITE}/`, ...words });
    assert.deepEqual(shareCard(written), words, "read as it was written");
    assert.throws(() => shareCard("<head></head>"), /0 matches/);
  });

  test("the page of an address that is none is not to be listed, and names no address", () => {
    const head = of(pageHead(shell, { url: null, ...words }));
    assert.deepEqual(head.meta("robots"), ["noindex"]);
    assert.deepEqual(head.canonical, []);
    // Nor anything a card is made of: `og:url` would make it the front page's.
    assert.deepEqual(head.shared, []);
    assert.equal(head.title, words.title);
    assert.deepEqual(head.meta("description"), [words.description]);
  });

  test("a shell without one of them fails the build", () => {
    assert.throws(() => pageHead(shell.replace("og:url", "og:link"), { url: `${SITE}/`, ...words }), /0 matches/);
  });
});

describe("one page for every reader", () => {
  const { document } = createJsdom("").window;
  const parse = (html: string) => {
    const root = document.createElement("div");
    root.innerHTML = html;
    return root;
  };
  const folding: Folding = { values: READER_VALUES, attr: READER_ATTR, token, settle: (root, reader) => settle(root, reader), parse, whole: ["[data-row]"], ignored: { main: ["data-says"] } };
  const left = (html: string, reader: Partial<Reader>) => {
    const root = parse(html);
    settle(root, { ...anyReader(), ...reader });
    return root.innerHTML;
  };

  test("the parts that differ are there for each, and only the reader's is left", () => {
    const draw = ({ theme, os }: Reader) => `<main><b>${theme}</b><p>the same</p><i>${os === "linux" ? "tar" : "dmg"}</i></main>`;
    const page = fold("x", draw, anyReader(), folding);
    assert.equal(page.match(/<p>/g)?.length, 1);
    assert.equal(page.match(/<b /g)?.length, 3);
    assert.equal(page.match(/<i /g)?.length, 2, "one for each drawing, not for each value");
    for (const theme of READER_VALUES.theme) for (const os of READER_VALUES.os) assert.equal(left(page, { theme, os }), draw({ ...anyReader(), theme, os }));
  });

  test("a part whose place in its row counts takes the row with it", () => {
    const page = fold("x", ({ offer }) => `<div data-row=""><a>${offer}</a><a>all</a></div>`, anyReader(), folding);
    assert.equal(page.match(/data-row/g)?.length, READER_VALUES.offer.length);
  });

  test("what cannot be told apart part by part fails the build", () => {
    assert.throws(() => fold("x", ({ theme, motion }) => `<p>${theme} ${motion}</p>`, anyReader(), folding), /depends on more than the reader's/);
    assert.throws(() => fold("x", ({ theme }) => (theme === "dark" ? "<p>a</p><p>b</p>" : "<p>a</p>"), anyReader(), folding), /the whole page depends on the reader's theme/);
    let n = 0;
    assert.throws(() => fold("x", ({ theme }) => `<p>${theme}</p><i>${++n}</i>`, anyReader(), folding), /depends on more than the reader's/, "drawn differently every time");
    // Two of a reader's settings, in parts the build looks at one by one.
    assert.throws(() => fold("x", ({ theme, motion }) => `<p>${theme === "dark" && motion === "reduce" ? "both" : "not both"}</p>`, anyReader(), folding), /the page for \{"theme":"dark","motion":"reduce"[^}]*\} depends on more than/);
  });

  test("what nothing shows may differ", () => {
    const page = fold("x", ({ os }) => `<main data-says="${os}"><p>the same</p></main>`, anyReader(), folding);
    assert.equal(page, '<main data-says="macos-app"><p>the same</p></main>');
  });

  test("before any script the stylesheet shows one drawing of each part: the reader's, or the first", () => {
    const style = readerCss();
    for (const dimension of dimensions()) {
      const values = READER_VALUES[dimension] as readonly string[];
      const { window } = createJsdom(`<style>${style}</style>${values.map((value) => `<p ${READER_ATTR}="${token(dimension, value)}">${value}</p>`).join("")}<p id="both" ${READER_ATTR}="${values.map((value) => token(dimension, value)).join(" ")}">all</p>`);
      const shown = () => [...window.document.querySelectorAll("p")].filter((p) => window.getComputedStyle(p).display !== "none").map((p) => p.textContent);
      assert.deepEqual(shown(), [anyReader()[dimension], "all"], `${dimension}, nothing known`);
      for (const value of values) {
        window.document.documentElement.setAttribute(`${READER_ATTR}-${dimension}`, value);
        assert.deepEqual(shown(), [value, "all"], `${dimension}=${value}`);
      }
    }
  });
});
