import { Link, useParams } from "@tanstack/react-router";
import { useTranslation } from "react-i18next";
import { Content } from "@/components/panel";
import { buttonVariants } from "@/components/ui/button";
import { cn } from "@/lib/cn";
import { isCloud } from "@/lib/hub/config";
import { useApps } from "@/lib/machines/queries";

/**
 * Shown on `/apps/$id` in cloud mode: embedded app frames (`/embed/<id>/`) are
 * not bridged through the cloud tunnel yet, so VS Code cannot open here.
 */
function CloudAppUnavailable() {
  const { t } = useTranslation();
  return (
    <Content className="items-center justify-center px-6">
      <div data-testid="cloud-app-unavailable" className="flex max-w-md flex-col items-center gap-3 text-center">
        <p className="text-ui text-muted">
          {t("VS Code opens only in Droppen on the device itself: in the desktop app or at its local address.")}
        </p>
        <Link to="/sessions" className={cn(buttonVariants({ variant: "secondary" }), "pointer-coarse:min-h-11")}>
          {t("back to sessions")}
        </Link>
      </div>
    </Content>
  );
}

function LocalAppView() {
  const { t } = useTranslation();
  const { id } = useParams({ from: "/apps/$id" });

  const { data: apps } = useApps();
  const app = apps?.find((a) => a.id === id);

  if (apps && !app) {
    return (
      <Content className="items-center justify-center gap-2">
        <div className="font-mono text-xs text-muted">{t("this app instance is closed")}</div>
        <Link to="/sessions" className="font-mono text-2xs text-accent hover:underline">
          {t("back to sessions")}
        </Link>
      </Content>
    );
  }

  return <div className="flex-1" />;
}

/**
 * Routed placeholder for an embedded app. Locally the actual iframe lives in
 * the keep-alive <AppFrames> layer (see app-frames.tsx) so it survives route
 * switches; in cloud mode (`/embed/<id>/` not bridged yet) this renders a clear
 * notice without mounting an iframe or querying `/api/apps`.
 */
export function AppView() {
  if (isCloud()) return <CloudAppUnavailable />;
  return <LocalAppView />;
}
