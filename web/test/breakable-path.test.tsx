import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { BreakablePath, splitPathSegments } from "../src/components/breakable-path.js";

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

test("BreakablePath keeps outer inline-block with inline text, <wbr> after separators, no nowrap, and exact text", () => {
  const path = "/Users/alex/.local/share/remote-hand/instances/droppen-app/claude/projects";
  const html = renderToStaticMarkup(<BreakablePath path={path} className="font-mono text-2xs text-muted" />);
  assert.match(html, /^<span data-breakable-path="" class="inline-block max-w-full align-baseline \[overflow-wrap:anywhere\]/);
  // Only the outer wrapper uses inline-block, and no segment forces nowrap so narrow cells never clip.
  assert.equal(html.match(/<span\b/g)?.length, 1, "no nested span wrappers inside BreakablePath");
  assert.doesNotMatch(html, /\bwhitespace-nowrap\b/, "no segment forces nowrap");
  assert.equal(html.match(/<wbr\/>/g)?.length, 8);
  const plainText = html.replace(/<[^>]+>/g, "");
  assert.equal(plainText, path);
  assert.doesNotMatch(plainText, /[\u200b\u200c\u200d\ufeff\u00ad]/);
});
