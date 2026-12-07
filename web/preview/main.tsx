/**
 * Entry point for the standalone frontend preview (`pnpm dev:preview`).
 *
 * Isolates browser storage and sets the initial application route before
 * loading any `@/` application module so `i18n`, theme, and TanStack Router
 * boot directly into the requested preview scenario without touching real
 * browser storage or registering the production service worker.
 */
import { installPreviewStorage, type PreviewStorageHandle } from "./storage-isolation";
import { parsePreviewUrl, resolveInitialRoute } from "./url-state";

function renderFatalError(title: string, detail: string): void {
  const root = document.getElementById("root") ?? document.body;
  root.replaceChildren();
  const box = document.createElement("main");
  box.setAttribute("role", "alert");
  box.style.cssText =
    "max-width:40rem;margin:3rem auto;padding:1.25rem;border:1px solid #d4d4d8;font-family:ui-monospace,monospace;font-size:13px;line-height:1.5;";
  const heading = document.createElement("h1");
  heading.textContent = title;
  heading.style.cssText = "margin:0 0 0.5rem;font-size:15px;font-weight:600;";
  const body = document.createElement("p");
  body.textContent = detail;
  body.style.cssText = "margin:0;color:#52525b;";
  box.append(heading, body);
  root.append(box);
}

let storage: PreviewStorageHandle;
try {
  storage = installPreviewStorage();
} catch (err) {
  const detail = err instanceof Error ? err.message : String(err);
  renderFatalError("Preview storage isolation failed", detail);
  throw err;
}

// Warn if a production Service Worker is already controlling this origin.
if (typeof navigator !== "undefined" && navigator.serviceWorker?.controller) {
  console.warn(
    "[droppen-preview] A Service Worker is controlling this origin. " +
      "Run preview on its dedicated origin (default port 5181) or unregister the worker to avoid cached production responses.",
  );
}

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

void Promise.all([import("./styles"), import("./bootstrap")]).then(([, { bootPreview }]) =>
  bootPreview(initialConfig, storage),
);
