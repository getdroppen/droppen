// Shared settings page shell and framed-group skeleton: every settings category
// renders through `SettingsPage` (single 48rem centered column, no drafting
// Sheet or registration marks), leaving `components/sheet` and
// `components/ui/section-title` untouched for the Updates page.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { SettingRow, SettingsHeading, SettingsSection } from "../src/features/settings/layout.js";
import { SettingsPage } from "../src/features/settings/settings-page.js";
import { VoiceProvidersView } from "../src/features/settings/voice/voice-section.js";
import { makeI18n } from "./render.js";

const src = fileURLToPath(new URL("../src", import.meta.url));
const read = (rel: string) => readFileSync(`${src}/${rel}`, "utf8");
const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

test("SettingsPage renders one centered 48rem column with no drafting Sheet or registration marks", () => {
  const html = renderToStaticMarkup(
    <SettingsPage>
      <p>settings body</p>
    </SettingsPage>,
  );
  assert.equal(html.match(/data-settings-page=""/g)?.length, 1);
  assert.equal(html.match(/data-settings-column=""/g)?.length, 1);
  assert.match(html, /overflow-y-auto/);
  assert.match(html, /mx-auto[^"]*max-w-3xl/);
  assert.match(html, /<p>settings body<\/p>/);
  assert.doesNotMatch(html, /data-sheet/);
  assert.doesNotMatch(html, /data-regmark/);
  assert.doesNotMatch(html, /sheet-mark/);
});

test("SettingsSection places a sentence-case sans heading outside a flat framed group box", () => {
  const html = renderToStaticMarkup(
    <SettingsSection title="preferences">
      <SettingRow label="Language" hint="Auto follows browser">
        <span>EN</span>
      </SettingRow>
    </SettingsSection>,
  );
  assert.match(html, /<h2 data-settings-heading="" class="[^"]*text-\[13px\] leading-\[18px\] font-semibold text-fg first-letter:uppercase[^"]*">preferences<\/h2><div data-settings-group-box=""/);
  assert.match(html, /data-settings-group-box="" class="[^"]*rounded-md border border-border bg-card divide-y divide-border/);
  assert.doesNotMatch(html, /shadow-card/);
  assert.doesNotMatch(html, /label-caps/);
  assert.match(html, /data-setting-row="" class="[^"]*grid-cols-\[minmax\(0,1fr\)_14rem\]/);
  assert.match(html, /data-setting-control="" class="[^"]*justify-end/);
});

test("SettingsHeading is a settings-owned heading rather than components/ui/section-title", () => {
  const html = renderToStaticMarkup(<SettingsHeading>signed-in devices</SettingsHeading>);
  assert.match(html, /^<h2 data-settings-heading=""/);
  assert.doesNotMatch(html, /label-caps/);
});

test("VoiceProvidersView renders inside SettingsPage without duplicate outer page padding", () => {
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <VoiceProvidersView
        state={{ kind: "ready", providers: [], defaultId: null }}
        onAdd={() => undefined}
        onEdit={() => undefined}
        onDelete={() => undefined}
        onSetDefault={() => undefined}
      />
    </I18nextProvider>,
  );
  assert.equal(html.match(/data-settings-page=""/g)?.length, 1);
  assert.doesNotMatch(html, /data-sheet/);
  assert.match(html, /<div data-voice-section=""><div class="w-full max-w-3xl flex flex-col gap-3">/);
  assert.match(html, /data-voice-empty="" class="[^"]*rounded-md border border-border bg-card/);
});

test("all eight settings categories render through SettingsPage and never import Sheet directly", () => {
  const categoryFiles = [
    "features/settings/settings-view.tsx",
    "features/settings/agents/agents-section.tsx",
    "features/settings/mcp/mcp-servers-section.tsx",
    "features/settings/voice/voice-section.tsx",
    "features/settings/access-section.tsx",
    "features/settings/security-section.tsx",
    "features/link/link-settings.tsx",
    "plugins/plugins-section.tsx",
    "features/settings/schedule-section.tsx",
    "features/settings/desktop-app-section.tsx",
  ];
  for (const file of categoryFiles) {
    const source = read(file);
    assert.match(source, /SettingsPage/, `${file} must render through SettingsPage`);
    assert.doesNotMatch(source, /components\/sheet/, `${file} must not import components/sheet directly`);
  }
  assert.match(read("features/updates/updates-view.tsx"), /components\/sheet/, "Updates page keeps Sheet untouched");
  assert.match(read("features/updates/updates-view.tsx"), /components\/ui\/section-title/, "Updates page keeps SectionTitle untouched");
});
