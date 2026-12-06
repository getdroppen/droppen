/**
 * Entry point for the standalone frontend preview (`pnpm dev:preview`).
 *
 * Isolates browser storage and sets the initial application route before
 * loading any `@/` application module so `i18n`, theme, and TanStack Router
 * boot directly into the requested preview scenario without touching real
 * browser storage or registering the production service worker.
 */
import { installPreviewStorage } from "./storage-isolation";
import { parsePreviewUrl, resolveInitialRoute } from "./url-state";

const storage = installPreviewStorage();
const initialConfig = parsePreviewUrl(window.location.href);

if (initialConfig.theme) {
  storage.local.setItem("rh.theme", initialConfig.theme);
  document.documentElement.classList.toggle("dark", initialConfig.theme === "dark");
}
if (initialConfig.lang) {
  storage.local.setItem("rh.lang", initialConfig.lang);
}

const initialRoute = resolveInitialRoute(window.location, initialConfig);
window.history.replaceState(null, "", initialRoute);

void import("./bootstrap").then(({ bootPreview }) => bootPreview(initialConfig, storage));
