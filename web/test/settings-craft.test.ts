// The settings page's craft pass (getdroppen/droppen#133, single-column framed
// groups): one skeleton for every section, one control vocabulary, no accent
// tints and no `bg-raised` chips. The measurements themselves live in
// `features/settings/settings-page.tsx` and `features/settings/layout.tsx`
// (the page shell, framed group, heading, and row components) and the shared
// field and button; this pins that the sections keep using them and that the
// old ad-hoc classes do not come back.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import test from "node:test";

const src = fileURLToPath(new URL("../src", import.meta.url));
const read = (rel: string) => readFileSync(`${src}/${rel}`, "utf8");

const SETTINGS = [
  "features/settings/settings-page.tsx",
  "features/settings/layout.tsx",
  "features/settings/settings-view.tsx",
  "features/settings/accounts-section.tsx",
  "features/settings/legacy-schedule-section.tsx",
  "features/schedule/schedules-page.tsx",
  "features/schedule/schedule-row.tsx",
  "features/schedule/schedule-runs.tsx",
  "features/settings/security-section.tsx",
  "features/settings/account-wizards.tsx",
  "features/settings/limit-events-panel.tsx",
  "features/settings/desktop-app-section.tsx",
  "features/setup/settings-section.tsx",
  "features/link/link-settings.tsx",
];

test("the settings skeleton is one shared set of framed-group measurements", () => {
  const page = read("features/settings/settings-page.tsx");
  assert.match(page, /SETTINGS_COLUMN_MAX_WIDTH/, "one shared 60rem centered column constant");
  assert.match(page, /mx-auto/, "centered in the canvas");
  assert.doesNotMatch(page, /components\/sheet/, "settings no longer uses the drafting Sheet");
  assert.doesNotMatch(page, /RegMark/, "settings draws no registration marks");

  const layout = read("features/settings/layout.tsx");
  assert.match(layout, /SETTINGS_COLUMN_MAX_WIDTH\s*=\s*"max-w-\[60rem\]"/, "one 60rem content column");
  assert.match(layout, /SETTINGS_PROSE_MAX_WIDTH\s*=\s*"max-w-\[40rem\]"/, "40rem prose measure cap");
  assert.match(layout, /rounded-md/, "6px framed group box");
  assert.match(layout, /border-border/, "1px group border");
  assert.match(layout, /bg-card/, "card group surface");
  assert.doesNotMatch(layout, /shadow-card/, "flat framed groups, no drop shadow");
  assert.match(layout, /divide-y divide-border/, "1px dividers between rows");
  assert.match(layout, /grid-cols-\[minmax\(0,1fr\)_14rem\]/, "flexible label / 14rem right control");
  assert.match(layout, /justify-end/, "controls flush to the group box's right edge");
  assert.match(layout, /gap-6/, "24px between label and control");
  assert.match(layout, /min-h-14/, "56px rows with a hint");
  assert.match(layout, /min-h-11/, "44px tight rows");
  assert.match(layout, /text-ui font-semibold text-fg first-letter:uppercase/, "13px/600 sentence-case sans group heading");
  assert.match(layout, /mb-2/, "8px under a section heading");
  assert.doesNotMatch(layout, /components\/ui\/section-title/, "settings uses its own heading");

  const field = read("components/ui/input.tsx");
  assert.match(field, /h-8/, "32px fields");
  assert.match(field, /max-md:h-10/, "40px fields on a phone");
  assert.match(field, /max-md:text-base/, "16px fields on a phone");
  const button = read("components/ui/button.tsx");
  assert.match(button, /h-7/, "28px actions");
  assert.match(button, /text-xs/, "sans 12");
  assert.match(button, /font-medium/, "500 weight");
  assert.doesNotMatch(button, /font-mono/, "not hand-written mono 11");
});

test("the settings header keeps 12px inset and places the 24px ghost device picker on its own row under the panel header", () => {
  const view = read("features/settings/settings-view.tsx");
  assert.match(view, /<header[^>]*px-3/, "the page title at 12px");
  assert.match(view, /<PanelHeader title=\{t\("Settings"\)\} \/>/, "PanelHeader keeps its default single-title layout");
  assert.match(view, /data-settings-device-bar=""[\s\S]{0,120}\{devices\}/, "desktop device picker sits on its own row under PanelHeader");
  assert.match(view, /<DevicePicker[\s\S]{0,160}\bghost\b[\s\S]{0,160}\bunbounded\b/, "24px borderless unbounded device picker");
});

test("four or more options are a select: font size and the five languages are not segmented", () => {
  const view = read("features/settings/settings-view.tsx");
  assert.match(view, /import \{ SelectField \} from "@\/components\/ui\/select"/);
  assert.match(view, /aria-label=\{t\("font size"\)\}[\s\S]{0,400}value: "xlarge"/);
  assert.match(view, /aria-label=\{t\("language"\)\}[\s\S]{0,400}label: "日本語"/);
  assert.doesNotMatch(view, /w-56|w-72/);
});

test("no settings section keeps an accent tint or a raised chip", () => {
  for (const file of SETTINGS) {
    const source = read(file);
    assert.doesNotMatch(source, /hover:bg-accent\//, `${file}: accent tint on hover`);
    assert.doesNotMatch(source, /bg-accent\/(10|15)/, `${file}: accent tint`);
    // `bg-raised` is only a well (a `pre` or a code line) or a disabled field.
    for (const line of source.split("\n")) {
      if (!/bg-raised/.test(line)) continue;
      assert.ok(/<(pre|code)|disabled:bg-raised|const command/.test(line), `${file}: raised chip: ${line.trim()}`);
    }
  }
});

test("focus is never disabled: fields and pickers do not opt out of the ink ring", () => {
  for (const file of ["components/ui/input.tsx", "components/ui/combobox.tsx", "components/ui/select.tsx", "components/ui/tabs.tsx", "features/machines/device-picker.tsx"]) {
    const source = read(file);
    assert.doesNotMatch(source, /focus:outline-none/, `${file}: focus ring removed`);
  }
  assert.doesNotMatch(read("components/ui/tabs.tsx"), /-outline-offset/, "no ring drawn inside the ink fill");
});
