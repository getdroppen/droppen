import { useRouterState } from "@tanstack/react-router";
import { CircleNotchIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { CANVAS } from "@/components/panel";
import { cn } from "@/lib/cn";
import { useUnsavedState } from "@/lib/unsaved-state";
import { useApps } from "@/lib/machines/queries";
import { useVisited } from "@/lib/use-visited";

function AppFrame({ id, title }: { id: string; title: string }) {
  const { t } = useTranslation();
  const [loaded, setLoaded] = useState(false);
  return (
    <div data-canvas="" className={cn("relative flex size-full", CANVAS)}>
      {!loaded && (
        <div className="absolute inset-0 flex items-center justify-center gap-2 bg-bg">
          <CircleNotchIcon className="size-4 animate-spin text-muted" />
          <span className="font-mono text-2xs text-muted">{t("starting {{name}}…", { name: title })}</span>
        </div>
      )}
      <iframe
        src={`/embed/${id}/`}
        title={title}
        onLoad={() => setLoaded(true)}
        className="size-full border-0"
        // An embedded app is served from our own origin, so its frame would
        // otherwise get the microphone the page was given: never a capture device.
        // Required in the Linux desktop app: it holds where the frame guard does not
        // (desktop/src-tauri/src/frame-media-guard.js).
        allow="clipboard-read; clipboard-write; microphone 'none'; camera 'none'; display-capture 'none'"
      />
    </div>
  );
}

/**
 * Keep-alive layer for embedded apps, rendered over the routed view. An app's
 * iframe mounts on first visit and stays mounted (just hidden) while other
 * routes show, so switching to a session and back does not reload VSCode.
 * Frames unmount only when their instance is closed.
 */
export function AppFrames() {
  const activeId = useRouterState({
    select: (s) => /^\/apps\/([\w-]+)/.exec(s.location.pathname)?.[1] ?? null,
  });
  const { data: apps } = useApps({
    // Poll only while viewing an app or when running app instances exist, so
    // idle tabs/machines without embedded apps do not send 240 RPCs/hour.
    refetchInterval: (query) => (activeId !== null || (query.state.data?.length ?? 0) > 0 ? 15_000 : false),
  });

  // Mount on visit, prune instances the server no longer lists. A freshly
  // created app is already in the cache (AppsRail writes it on success), so
  // pruning strictly by the list is safe.
  const next = useVisited(activeId, apps ? apps.map((a) => a.id) : null);
  useUnsavedState("app-frame", next.length > 0);

  return (
    <>
      {next.map((id) => (
        <div key={id} className={cn("absolute inset-0 z-10 bg-bg md:bg-app md:p-2", id !== activeId && "hidden")}>
          <AppFrame id={id} title={apps?.find((a) => a.id === id)?.title ?? "app"} />
        </div>
      ))}
    </>
  );
}
