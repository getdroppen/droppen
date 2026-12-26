import { IconContext } from "@phosphor-icons/react";
import { type ReactNode, StrictMode } from "react";
import { AppErrorBoundary } from "@/components/error-boundary";
import { SiteApp } from "@/features/landing/site-app";
import { ICON_CONTEXT } from "@/lib/icon";

/** What `main.tsx` puts around every page it draws. */
export function withIcons(children: ReactNode): ReactNode {
  return <IconContext.Provider value={ICON_CONTEXT}>{children}</IconContext.Provider>;
}

/** The public pages, as `main.tsx` draws them on a site host: the same tree when drawn ahead of time and when taken over. */
export function SitePages() {
  return (
    <StrictMode>
      <AppErrorBoundary>
        <SiteApp />
      </AppErrorBoundary>
    </StrictMode>
  );
}
