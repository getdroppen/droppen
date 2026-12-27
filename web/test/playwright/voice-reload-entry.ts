/**
 * Test-only preview bootstrap for voice input lost with the page
 * (`e2e/preview-tests/voice-reload.spec.ts`): the preview app, its mock
 * server and its synthetic microphone, booted as `pnpm dev:preview` boots
 * them (`preview/main.tsx`), but with this tab's own `sessionStorage`. The
 * preview keeps one in the page's memory, which a reload empties; a tab keeps
 * its own across a reload, and voice input's mark relies on that.
 * `localStorage` and IndexedDB stay the preview's.
 *
 * Its query is the preview's (`?scenario`, `?theme`, `?lang`, `?chrome`,
 * `?route`), kept in the tab for the reload: once booted, the page is at the
 * app's address, and the spec serves this page there again when it reloads.
 *
 * Served by `pnpm dev:preview` at `/test/playwright/voice-reload-preview.html`;
 * in neither the production nor the preview build.
 */
import { getScenarioMeta } from "../../fixtures/scenarios/meta";
import { installPreviewStorage, type PreviewStorageHandle } from "../../preview/storage-isolation";
import { parsePreviewUrl } from "../../preview/url-state";

const PAGE = "/test/playwright/voice-reload-preview.html";
/** The query this page was first opened with, kept in the tab. */
const QUERY = "voice-reload-preview.query";

const tab = window.sessionStorage;
const first = window.location.pathname === PAGE;
if (first) tab.setItem(QUERY, window.location.search);
const config = parsePreviewUrl(`${window.location.origin}/${tab.getItem(QUERY) ?? ""}`);

const isolated = installPreviewStorage();
Object.defineProperty(window, "sessionStorage", { configurable: true, enumerable: true, writable: true, value: tab });
// The preview's own in all but `session`: a scenario still starts from no stored state
// of the preview's (`reset`), and the tab's is what a reload keeps.
const storage: PreviewStorageHandle = { ...isolated, session: tab };

if (config.theme) {
  storage.local.setItem("rh.theme", config.theme);
  document.documentElement.classList.toggle("dark", config.theme === "dark");
}
if (config.lang) storage.local.setItem("rh.lang", config.lang);
if (first) window.history.replaceState(null, "", config.route ?? getScenarioMeta(config.scenario).defaultRoute);

void Promise.all([import("../../preview/styles"), import("../../preview/bootstrap")]).then(([, { bootPreview }]) =>
  bootPreview(config, storage),
);
