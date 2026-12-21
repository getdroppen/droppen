import type { ReactNode } from "react";

export interface SettingsPageProps {
  children: ReactNode;
}

/**
 * Shared outer page shell for every settings category (docs/ui-spec.md §3).
 *
 * Renders one centered 48rem (`max-w-3xl`) column inside its own scroll area
 * with no drafting sheet or registration marks, leaving the sheet primitive
 * untouched for the Updates page.
 */
export function SettingsPage({ children }: SettingsPageProps) {
  return (
    <div
      data-settings-page=""
      className="min-h-0 flex-1 overflow-y-auto px-3 py-4 [scrollbar-gutter:stable_both-edges] md:px-6 md:py-6"
    >
      <div data-settings-column="" className="mx-auto flex w-full max-w-3xl flex-col gap-6">
        {children}
      </div>
    </div>
  );
}
