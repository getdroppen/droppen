import type { ReactNode } from "react";
import { SETTINGS_COLUMN_MAX_WIDTH } from "@/features/settings/layout";
import { cn } from "@/lib/cn";

export interface SettingsPageProps {
  children: ReactNode;
}

/**
 * Shared outer page shell for every settings category and the Updates page
 * (docs/ui-spec.md §3).
 *
 * Renders one centered 60rem (`SETTINGS_COLUMN_MAX_WIDTH`) column inside its
 * own scroll area with no drafting sheet or registration marks.
 */
export function SettingsPage({ children }: SettingsPageProps) {
  return (
    <div
      data-settings-page=""
      className="min-h-0 flex-1 overflow-y-auto px-3 py-4 [scrollbar-gutter:stable_both-edges] md:px-6 md:py-6"
    >
      <div data-settings-column="" className={cn("mx-auto flex w-full flex-col gap-6", SETTINGS_COLUMN_MAX_WIDTH)}>
        {children}
      </div>
    </div>
  );
}
