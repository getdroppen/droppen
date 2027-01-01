/*
 * Settings → Desktop app (`features/settings/desktop-app-section.tsx`), as the
 * app's own window shows it, from fixed state via the shared `web/fixtures/`
 * mock desktop bridge: `&platform=darwin|linux`, `&tray=1|0`,
 * `&state=on|off|approval|failed|translocated|no-login`, `&lang=`.
 */
import { createRoot } from "react-dom/client";
import { DesktopAppSection } from "@/features/settings/desktop-app-section";
import { applyLanguage, type LanguagePref } from "@/i18n";
import type { DesktopSettingsState } from "@/lib/desktop-app";
import { installMockDesktopBridge } from "../fixtures/mock-desktop";

/** What the app says of Start at Login, per state; `no-login` offers none. */
const STATES: Record<string, DesktopSettingsState> = {
  on: { checked: true, enabled: true, note: null },
  off: { checked: false, enabled: true, note: null },
  approval: { checked: true, enabled: true, note: "needsApproval" },
  failed: { checked: false, enabled: true, note: "turnOnFailed" },
  translocated: { checked: false, enabled: false, note: null },
  "no-login": { checked: false, enabled: true, note: null },
};

export async function mountDesktopApp(query: URLSearchParams): Promise<void> {
  const platform = query.get("platform") ?? "darwin";
  const tray = query.get("tray") ?? "1";
  const state = STATES[query.get("state") ?? "on"] ?? STATES.on!;
  const lang = (query.get("lang") as LanguagePref | null) ?? "en";
  installMockDesktopBridge({
    startAtLogin: query.get("state") !== "no-login",
    trayHost: tray !== "0",
    settingsState: state,
  });
  await applyLanguage(lang);
  createRoot(document.getElementById("root")!).render(
    <div data-fixture-root="" data-system={platform} data-tray={tray} className="@container/settings mx-auto max-w-[60rem] p-4">
      <header className="mb-3 flex h-8 items-center border-b border-border px-4 text-[13px] font-semibold">Settings · Desktop app</header>
      <DesktopAppSection />
    </div>,
  );
}
