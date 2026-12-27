/**
 * Entry point for the isolated public website preview (`pnpm build:preview:www`).
 *
 * Isolates browser storage before loading any `@/` module, renders the six
 * public website routes (`/`, `/download`, `/pricing`, `/security`, `/privacy`,
 * `/terms`) via `FrontPageView` with relative-path navigation (falling back to
 * `"landing"` for any non-public path), and supplies a local in-memory mock
 * `WaitlistApi` so the bundle never contacts any hub or registers a service
 * worker.
 */
import type { WaitlistApi } from "@/lib/hub/waitlist";
import { installPreviewStorage } from "./storage-isolation";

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

let storage: ReturnType<typeof installPreviewStorage>;
try {
  storage = installPreviewStorage();
} catch (err) {
  const detail = err instanceof Error ? err.message : String(err);
  renderFatalError("Website preview storage isolation failed", detail);
  throw err;
}

const params = new URLSearchParams(window.location.search);
const requestedTheme = params.get("theme");
if (requestedTheme === "light" || requestedTheme === "dark") {
  storage.local.setItem("rh.theme", requestedTheme);
}
const requestedLang = params.get("lang");
if (
  requestedLang === "en" ||
  requestedLang === "zh-CN" ||
  requestedLang === "zh-TW" ||
  requestedLang === "ja"
) {
  storage.local.setItem("rh.lang", requestedLang);
}

/** The pictures of the two READMEs instead of a page (`scripts/product-shots.mjs`). */
const readmePicture = params.get("picture");

const mockWaitlistApi: WaitlistApi = {
  async joinWaitlist() {
    // Pure in-memory preview mock: succeeds locally without any network call.
  },
};

type FrontPageViewComponent = typeof import("@/features/landing/front-pages").FrontPageView;
type FrontPageFn = typeof import("@/features/landing/route").frontPage;
type UsePathnameFn = typeof import("@/features/landing/route").usePathname;

function WebsitePreviewApp({
  View,
  resolvePage,
  usePath,
}: {
  View: FrontPageViewComponent;
  resolvePage: FrontPageFn;
  usePath: UsePathnameFn;
}) {
  const pathname = usePath();
  const page = resolvePage(pathname) ?? "landing";
  return <View page={page} signedIn={false} api={mockWaitlistApi} />;
}

async function bootWebsitePreview(): Promise<void> {
  const [
    ,
    { StrictMode },
    { createRoot },
    { IconContext },
    { AppErrorBoundary },
    { FrontPageView },
    { frontPage, usePathname },
    { rootInLanguage },
    { ICON_CONTEXT },
    { applyThemeMode, storedThemeMode },
  ] = await Promise.all([
    import("@/index.css"),
    import("react"),
    import("react-dom/client"),
    import("@phosphor-icons/react"),
    import("@/components/error-boundary"),
    import("@/features/landing/front-pages"),
    import("@/features/landing/route"),
    import("@/i18n"),
    import("@/lib/icon"),
    import("@/lib/theme"),
  ]);

  applyThemeMode(storedThemeMode());

  const container = document.getElementById("root");
  if (!container) {
    renderFatalError("Website preview failed to mount", "Missing #root container.");
    return;
  }

  const root = rootInLanguage(createRoot(container), (children) => (
    <IconContext.Provider value={ICON_CONTEXT}>{children}</IconContext.Provider>
  ));

  if (readmePicture === "readme-app" || readmePicture === "readme-phone") {
    const { ReadmePicture } = await import("./readme-picture");
    root.render(<ReadmePicture picture={readmePicture} />);
    return;
  }

  root.render(
    <StrictMode>
      <AppErrorBoundary>
        <WebsitePreviewApp View={FrontPageView} resolvePage={frontPage} usePath={usePathname} />
      </AppErrorBoundary>
    </StrictMode>,
  );
}

void bootWebsitePreview().catch((err: unknown) => {
  const detail = err instanceof Error ? err.message : String(err);
  renderFatalError("Website preview failed to load", detail);
});
