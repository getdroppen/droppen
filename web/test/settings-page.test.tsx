// Shared settings page shell: every settings category renders through
// `SettingsPage` so future layout changes happen in one place while keeping
// `components/sheet` untouched for the Updates page.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { SettingsPage } from "../src/features/settings/settings-page.js";

const src = fileURLToPath(new URL("../src", import.meta.url));
const read = (rel: string) => readFileSync(`${src}/${rel}`, "utf8");

test("framed SettingsPage renders the drafting Sheet with optional uniform padding", () => {
  const plain = renderToStaticMarkup(
    <SettingsPage>
      <p>general body</p>
    </SettingsPage>,
  );
  assert.equal(plain.match(/data-sheet=""/g)?.length, 1);
  assert.match(plain, /@container\/sheet/);
  assert.match(plain, /sheet-mark-1000/);
  assert.match(plain, /<p>general body<\/p>/);
  assert.doesNotMatch(plain, /data-sheet="" class="[^"]*\bp-3\b/);

  const padded = renderToStaticMarkup(
    <SettingsPage padding="all">
      <p>schedule body</p>
    </SettingsPage>,
  );
  assert.equal(padded.match(/data-sheet=""/g)?.length, 1);
  assert.match(padded, /data-sheet="" class="[^"]*\bp-3\b/);
  assert.match(padded, /<p>schedule body<\/p>/);
});

test("unframed SettingsPage omits Sheet and adds a wrapper only when padding or className is requested", () => {
  const bare = renderToStaticMarkup(
    <SettingsPage frame="none">
      <section data-testid="desktop-app-section">desktop body</section>
    </SettingsPage>,
  );
  assert.doesNotMatch(bare, /data-sheet/);
  assert.doesNotMatch(bare, /sheet-mark/);
  assert.equal(bare, '<section data-testid="desktop-app-section">desktop body</section>');

  const voice = renderToStaticMarkup(
    <SettingsPage frame="none" padding="page">
      <div data-voice-section="">voice body</div>
    </SettingsPage>,
  );
  assert.doesNotMatch(voice, /data-sheet/);
  assert.doesNotMatch(voice, /sheet-mark/);
  assert.equal(voice, '<div class="px-3 pt-3 pb-6"><div data-voice-section="">voice body</div></div>');
});

test("all eight settings categories render through SettingsPage and do not import Sheet directly", () => {
  const categoryFiles = [
    "features/settings/settings-view.tsx",
    "features/settings/agents/agents-section.tsx",
    "features/settings/mcp/mcp-servers-section.tsx",
    "features/settings/voice/voice-section.tsx",
    "features/settings/access-section.tsx",
    "features/settings/security-section.tsx",
    "plugins/plugins-section.tsx",
    "features/settings/schedule-section.tsx",
    "features/settings/desktop-app-section.tsx",
  ];
  for (const file of categoryFiles) {
    const source = read(file);
    assert.match(source, /SettingsPage/, `${file} must render through SettingsPage`);
    assert.doesNotMatch(source, /components\/sheet/, `${file} must not import components/sheet directly`);
  }
});
