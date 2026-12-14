/*
 * Lazy-loading recovery surfaces (`components/lazy-boundary.tsx`, `app/pane-tree-view.tsx`):
 * stale-deployment update card (`&state=stale`), offline/server error card (`&state=network`),
 * routed pane boundary (`&state=pane-routed`), and split pane boundary (`&state=pane-split`).
 */
import { createRoot } from "react-dom/client";
import { PaneFailed } from "@/app/pane-tree-view";
import { ChunkErrorCard, StaleViewCard } from "@/components/lazy-boundary";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { noop } from "./harness";

export async function mountLazyBoundary(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const state = query.get("state") ?? "stale";
  const sampleError = new TypeError("Importing a module script failed.");
  createRoot(document.getElementById("root")!).render(
    <div data-fixture-root="" className="flex h-full min-h-0 min-w-0 flex-col bg-bg">
      {state === "network" ? (
        <ChunkErrorCard onRetry={noop} onReload={noop} />
      ) : state === "pane-routed" ? (
        <PaneFailed error={sampleError} onReset={null} onClose={null} onReload={noop} />
      ) : state === "pane-split" ? (
        <PaneFailed error={sampleError} onReset={noop} onClose={noop} onReload={noop} />
      ) : (
        <StaleViewCard onReload={noop} />
      )}
    </div>,
  );
}
