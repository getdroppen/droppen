/*
 * The desktop app's update page (`features/updates/updates-view.tsx`) where the
 * app cannot update itself (`?fixture=updates&place=<place>&lang=<lang>`) or in
 * any synthetic update state (`?fixture=updates&preset=<preset|web>&lang=<lang>`),
 * using `createDesktopUpdateStatus` from `web/fixtures/mock-desktop.ts`.
 */
import { createRoot } from "react-dom/client";
import type { UpdatePlace, UpdateStatus } from "@/app/desktop-update";
import { UpdatesPage } from "@/features/updates/updates-view";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { createDesktopUpdateStatus, type DesktopUpdatePreset } from "../fixtures/mock-desktop";
import { noop } from "./harness";

const PRESETS = new Set<DesktopUpdatePreset>([
  "ready",
  "downloading",
  "idle",
  "checking",
  "installing",
  "restarting",
  "long-notes",
  "translocated",
  "package",
  "problem-signature",
]);

export async function mountUpdates(query: URLSearchParams): Promise<void> {
  const lang = (query.get("lang") as LanguagePref | null) ?? "en";
  await applyLanguage(lang);
  const preset = query.get("preset");
  const status: UpdateStatus | null =
    preset === "web"
      ? null
      : preset && PRESETS.has(preset as DesktopUpdatePreset)
        ? createDesktopUpdateStatus(preset as DesktopUpdatePreset, new Date(Date.now() - 5 * 60_000).toISOString())
        : {
            ...createDesktopUpdateStatus("idle"),
            current: "0.2.140",
            place: (query.get("place") as UpdatePlace | null) ?? "notWritable",
            lastChecked: null,
            notes: null,
          };
  createRoot(document.getElementById("root")!).render(
    <div data-fixture-root="" className="flex h-full min-h-0 min-w-0 flex-col">
      <UpdatesPage status={status} dismissed={null} onDismiss={noop} onRestart={noop} onCheck={noop} serverVersion="0.2.140" language={lang} />
    </div>,
  );
}
