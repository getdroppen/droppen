// Shared settings page shell and framed-group skeleton: every settings category
// and the Updates page render through `SettingsPage` (single 60rem centered
// column, no drafting Sheet or registration marks), and the removed `Sheet` /
// `SectionTitle` primitives do not return.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { List, ListRow } from "../src/components/ui/list.js";
import { BrowserSignInWaiting } from "../src/features/link/browser-sign-in.js";
import { SaveNotices } from "../src/features/schedule/editor/save-notices.js";
import { SettingRow, SettingsHeader, SettingsHeading, SettingsSection } from "../src/features/settings/layout.js";
import { McpServersView } from "../src/features/settings/mcp/mcp-servers-section.js";
import { SettingsPage } from "../src/features/settings/settings-page.js";
import { VoiceProvidersView } from "../src/features/settings/voice/voice-section.js";
import { makeI18n } from "./render.js";

const src = fileURLToPath(new URL("../src", import.meta.url));
const read = (rel: string) => readFileSync(`${src}/${rel}`, "utf8");
const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

function listTsFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = `${dir}/${entry}`;
    if (statSync(full).isDirectory()) out.push(...listTsFiles(full));
    else if (/\.tsx?$/.test(entry)) out.push(full);
  }
  return out;
}

test("SettingsPage renders one centered 60rem column with no drafting Sheet or registration marks", () => {
  const html = renderToStaticMarkup(
    <SettingsPage>
      <p>settings body</p>
    </SettingsPage>,
  );
  assert.equal(html.match(/data-settings-page=""/g)?.length, 1);
  assert.equal(html.match(/data-settings-column=""/g)?.length, 1);
  assert.match(html, /overflow-y-auto/);
  assert.match(html, /mx-auto[^"]*max-w-\[60rem\]/);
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
  assert.match(html, /<h2 data-settings-heading="" class="text-ui [^"]*font-semibold text-fg first-letter:uppercase[^"]*">preferences<\/h2><div data-settings-group-box=""/);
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
  assert.match(html, /<div data-voice-section=""><div class="w-full max-w-\[60rem\] flex flex-col gap-3">/);
  assert.match(html, /data-voice-empty="" class="[^"]*rounded-md border border-border bg-card/);
});

test("all eight settings categories and the Updates page render through SettingsPage and never import Sheet or SectionTitle", () => {
  const categoryFiles = [
    "features/settings/settings-view.tsx",
    "features/settings/agents/agents-section.tsx",
    "features/settings/mcp/mcp-servers-section.tsx",
    "features/settings/voice/voice-section.tsx",
    "features/settings/access-section.tsx",
    "features/settings/security-section.tsx",
    "features/link/link-settings.tsx",
    "plugins/plugins-section.tsx",
    "features/settings/legacy-schedule-section.tsx",
    "features/schedule/schedules-page.tsx",
    "features/settings/desktop-app-section.tsx",
    "features/updates/updates-view.tsx",
  ];
  for (const file of categoryFiles) {
    const source = read(file);
    assert.match(source, /SettingsPage/, `${file} must render through SettingsPage`);
    assert.doesNotMatch(source, /components\/sheet/, `${file} must not import components/sheet directly`);
    assert.doesNotMatch(source, /components\/ui\/section-title/, `${file} must not import components/ui/section-title`);
  }
  assert.equal(existsSync(`${src}/components/sheet.tsx`), false, "unused components/sheet.tsx stays removed");
  assert.equal(existsSync(`${src}/components/ui/section-title.tsx`), false, "unused components/ui/section-title.tsx stays removed");
});

test("SettingsHeader unifies accounts, provider, and MCP headers on one 14px semibold borderless component", () => {
  const html = renderToStaticMarkup(
    <SettingsHeader
      data-mcp-header=""
      headingId="provider-heading-mcp"
      title="MCP servers"
      count={<span>3 servers</span>}
      actions={<button type="button">Add</button>}
    />,
  );
  assert.match(html, /^<header[^>]*data-settings-header=""[^>]*data-mcp-header=""/);
  assert.match(html, /<h2 id="provider-heading-mcp" tabindex="-1" class="[^"]*text-sm leading-5 font-semibold text-fg[^"]*first-letter:uppercase[^"]*">MCP servers<\/h2>/);
  assert.doesNotMatch(html, /\bborder-b\b/);
  assert.match(read("features/settings/agents/agents-section.tsx"), /<SettingsHeader\b/);
  assert.match(read("features/settings/mcp/mcp-servers-section.tsx"), /<SettingsHeader\b/);
});

test("settings and updates directories have zero label-caps, arbitrary font sizes, opacity borders, or translucent color blocks", () => {
  const files = [
    ...listTsFiles(`${src}/features/settings`),
    ...listTsFiles(`${src}/features/updates`),
    `${src}/features/link/link-settings.tsx`,
    `${src}/plugins/plugins-section.tsx`,
  ];
  assert.ok(files.length >= 20);
  for (const file of files) {
    const body = readFileSync(file, "utf8");
    assert.doesNotMatch(body, /\blabel-caps\b/, `${file} must not use label-caps`);
    assert.doesNotMatch(body, /\btext-\[/, `${file} must use font-size tokens instead of arbitrary text-[...]`);
    assert.doesNotMatch(body, /\bborder-[a-z-]+\/\d+/, `${file} must not use translucent border opacity modifiers`);
    assert.doesNotMatch(body, /\bbg-[a-z-]+\/\d+/, `${file} must not use translucent background opacity modifiers`);
  }
});

function elementClassTokens(html: string, pattern: RegExp): Set<string> {
  const match = pattern.exec(html);
  assert.ok(match?.[1], `expected element matching ${pattern} in ${html}`);
  return new Set(match[1].trim().split(/\s+/));
}

test("SettingsHeading and setting row labels keep text-ui in rendered class attributes", () => {
  const headingHtml = renderToStaticMarkup(<SettingsHeading className="mb-0 px-0">providers</SettingsHeading>);
  const headingClasses = elementClassTokens(headingHtml, /<h2[^>]*class="([^"]+)"/);
  for (const token of ["text-ui", "font-semibold", "text-fg", "first-letter:uppercase", "mb-0", "px-0"]) {
    assert.ok(headingClasses.has(token), `SettingsHeading missing ${token}: ${[...headingClasses].join(" ")}`);
  }
  assert.equal(headingClasses.has("mb-2"), false, "caller mb-0 overrides default mb-2");
  assert.equal(headingClasses.has("px-0.5"), false, "caller px-0 overrides default px-0.5");

  const rowHtml = renderToStaticMarkup(
    <SettingRow label="Language" hint="Auto follows browser">
      <span>EN</span>
    </SettingRow>,
  );
  const rowLabelClasses = elementClassTokens(rowHtml, /<div class="([^"]+)">Language<\/div>/);
  for (const token of ["text-ui", "font-medium", "text-fg"]) {
    assert.ok(rowLabelClasses.has(token), `SettingRow label missing ${token}: ${[...rowLabelClasses].join(" ")}`);
  }

  const voiceHtml = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <VoiceProvidersView
        state={{
          kind: "ready",
          providers: [
            {
              id: "vp-1",
              label: "Studio STT",
              preset: "custom",
              baseUrl: "https://speech.example.test/v1",
              model: "model-a",
              hasKey: true,
              keyHint: "••••1234",
            },
          ],
          defaultId: "vp-1",
        }}
        onAdd={() => undefined}
        onEdit={() => undefined}
        onDelete={() => undefined}
        onSetDefault={() => undefined}
      />
    </I18nextProvider>,
  );
  const voiceLabelClasses = elementClassTokens(voiceHtml, /<span class="([^"]+)">Studio STT<\/span>/);
  for (const token of ["text-ui", "font-medium", "text-fg", "min-w-0", "truncate"]) {
    assert.ok(voiceLabelClasses.has(token), `VoiceProvidersView label missing ${token}: ${[...voiceLabelClasses].join(" ")}`);
  }

  const headerHtml = renderToStaticMarkup(
    <SettingsHeader
      title="MCP servers"
      actions={<button type="button">Add</button>}
    />,
  );
  assert.match(headerHtml, /min-w-0 max-w-full flex-wrap items-center gap-2/);
  assert.doesNotMatch(headerHtml, /\bshrink-0\b/);
});

test("ListRow hideStatusOnMobile hides status explicitly on mobile while preserving error and meta", () => {
  const onlyStatus = renderToStaticMarkup(
    <List label="Demo">
      <ListRow layout="stacked-mobile" hideStatusOnMobile main={<span>Row</span>} status={<span>—</span>} />
    </List>,
  );
  assert.match(onlyStatus, /data-list-status="" class="[^"]*\bhidden @min-\[44rem\]\/list:block\b/);

  const withError = renderToStaticMarkup(
    <List label="Demo">
      <ListRow layout="stacked-mobile" hideStatusOnMobile main={<span>Row</span>} status={<span>—</span>} error="Failed" />
    </List>,
  );
  const statusContainerClass = withError.match(/data-list-status="" class="([^"]+)"/)?.[1] ?? "";
  assert.doesNotMatch(statusContainerClass, /\bhidden\b/, "status container stays visible when error is present");
  assert.match(withError, /data-signal="failed"[^>]*>Failed<\/div>/);

  const listSource = read("components/ui/list.tsx");
  assert.doesNotMatch(listSource, /has-\[/, "ListRow uses explicit hideStatusOnMobile rather than :has() heuristics");
  assert.match(listSource, /data-list-prepend="" className="[^"]*\bmr-3\b/, "prepend keeps 12px gap before leading column");
});

test("long explanatory states across MCP, Voice, BrowserSignIn, and SaveNotices cap measure at 40rem", () => {
  const mcpUnsupported = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <McpServersView
        state={{ kind: "unsupported" }}
        availableAgents={[]}
        onAdd={() => undefined}
        onEdit={() => undefined}
        onDelete={() => undefined}
        onToggle={() => undefined}
        onCheck={() => undefined}
        onLoadDetail={() => undefined}
      />
    </I18nextProvider>,
  );
  assert.match(mcpUnsupported, /data-mcp-unsupported=""[^>]*><p[^>]*max-w-\[40rem\]/);

  const mcpEmpty = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <McpServersView
        state={{ kind: "ready", servers: [] }}
        availableAgents={[]}
        onAdd={() => undefined}
        onEdit={() => undefined}
        onDelete={() => undefined}
        onToggle={() => undefined}
        onCheck={() => undefined}
        onLoadDetail={() => undefined}
      />
    </I18nextProvider>,
  );
  assert.match(mcpEmpty, /data-mcp-empty="" class="[^"]*max-w-\[40rem\]/);

  const voiceUnsupported = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <VoiceProvidersView
        state={{ kind: "unsupported" }}
        onAdd={() => undefined}
        onEdit={() => undefined}
        onDelete={() => undefined}
        onSetDefault={() => undefined}
      />
    </I18nextProvider>,
  );
  assert.match(voiceUnsupported, /data-voice-unsupported=""><p[^>]*max-w-\[40rem\]/);

  const browserWaiting = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <BrowserSignInWaiting
        attempt={{
          id: "att-1",
          handoffUrl: "https://droppen.app/handoff/abc",
          expiresMs: Date.UTC(2026, 11, 31, 1, 0),
          machine: { hostname: "laptop", fingerprint: "aa bb cc" },
        }}
        now={Date.UTC(2026, 11, 31, 0, 55)}
        onReopen={() => undefined}
        onCancel={() => undefined}
      />
    </I18nextProvider>,
  );
  assert.match(browserWaiting, /<ol class="[^"]*max-w-\[40rem\]/);
  assert.match(browserWaiting, /class="[^"]*max-w-\[40rem\][^"]*" data-testid="droppen-link-private"/);

  const conflictHtml = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <SaveNotices
        trouble={{ kind: "conflict", mergeable: true, changes: [], loses: true }}
        saving={false}
        onReload={() => undefined}
        onMine={() => undefined}
        onSaveAsNew={() => undefined}
        onRetryRetire={() => undefined}
        onLeave={() => undefined}
      />
    </I18nextProvider>,
  );
  assert.match(conflictHtml, /<p class="[^"]*max-w-\[40rem\][^"]*">This task was changed somewhere else/);
  assert.match(conflictHtml, /data-save-loses="" class="[^"]*max-w-\[40rem\]/);
});
