import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { BreakablePath, MAX_NOWRAP_SEGMENT_LENGTH, splitPathSegments } from "../src/components/breakable-path.js";

test("splitPathSegments keeps leading separators with the first component and splits only after separators", () => {
  assert.deepEqual(
    splitPathSegments("/Users/alex/.local/share/remote-hand/instances/droppen-app/claude/projects"),
    ["/Users/", "alex/", ".local/", "share/", "remote-hand/", "instances/", "droppen-app/", "claude/", "projects"],
  );
  assert.deepEqual(splitPathSegments("/Users/alex/.config/droppen/claude"), [
    "/Users/",
    "alex/",
    ".config/",
    "droppen/",
    "claude",
  ]);
  assert.deepEqual(splitPathSegments("//server/share/dir"), ["//server/", "share/", "dir"]);
  assert.deepEqual(splitPathSegments("C:\\Users\\alex\\droppen"), ["C:\\", "Users\\", "alex\\", "droppen"]);
  assert.deepEqual(splitPathSegments("/"), ["/"]);
  assert.deepEqual(splitPathSegments(""), []);
});

test("BreakablePath keeps outer inline-block, inline segments for browser Find, <wbr> after separators, and exact text", () => {
  const path = "/Users/alex/.local/share/remote-hand/instances/droppen-app/claude/projects";
  const html = renderToStaticMarkup(<BreakablePath path={path} className="font-mono text-2xs text-muted" />);
  assert.match(html, /^<span data-breakable-path="" class="inline-block max-w-full align-baseline \[overflow-wrap:anywhere\]/);
  // Inner segments must stay inline (not inline-block) so Chromium Cmd+F / window.find matches across `/`.
  assert.equal(html.match(/\binline-block\b/g)?.length, 1, "only the outer wrapper uses inline-block");
  assert.equal(html.match(/class="whitespace-nowrap"/g)?.length, 9);
  assert.equal(html.match(/<wbr\/>/g)?.length, 8);
  const plainText = html.replace(/<[^>]+>/g, "");
  assert.equal(plainText, path);
  assert.doesNotMatch(plainText, /[\u200b\u200c\u200d\ufeff\u00ad]/);
});

test("BreakablePath only applies whitespace-nowrap to segments within MAX_NOWRAP_SEGMENT_LENGTH", () => {
  const exact = `${"a".repeat(MAX_NOWRAP_SEGMENT_LENGTH - 1)}/`;
  const over = `${"b".repeat(MAX_NOWRAP_SEGMENT_LENGTH)}/`;
  const path = `/Users/${exact}${over}end`;
  const html = renderToStaticMarkup(<BreakablePath path={path} />);
  assert.match(html, new RegExp(`<span class="whitespace-nowrap">${exact.replace("/", "\\/")}</span>`));
  assert.match(html, new RegExp(`<span>${over.replace("/", "\\/")}</span>`), "segment longer than limit wraps normally");
  assert.equal(html.replace(/<[^>]+>/g, ""), path);
});
