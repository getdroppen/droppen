import type { ReactNode } from "react";
import { Sheet } from "@/components/sheet";

export type SettingsPageFrame = "sheet" | "none";
export type SettingsPagePadding = "none" | "all";

const PADDING_CLASS: Record<SettingsPagePadding, string | undefined> = {
  none: undefined,
  all: "p-3",
};

export interface SettingsPageProps {
  /**
   * Outer surface for a settings category.
   * - `"sheet"` (default): renders inside the drafting `Sheet`.
   * - `"none"`: renders without `Sheet` (currently used by Voice input and Desktop app).
   */
  frame?: SettingsPageFrame;
  /**
   * Outer padding applied to the page container.
   * - `"none"` (default): sections own their inner spacing.
   * - `"all"`: uniform 12px padding (`p-3`).
   */
  padding?: SettingsPagePadding;
  children: ReactNode;
}

/**
 * Shared outer page shell for every settings category.
 *
 * Isolates the settings views from `components/sheet` (which the Updates page
 * also uses) so all eight categories can evolve together without touching
 * shared primitives outside Settings.
 */
export function SettingsPage({
  frame = "sheet",
  padding = "none",
  children,
}: SettingsPageProps) {
  const paddingClass = PADDING_CLASS[padding];
  if (frame === "none") {
    return paddingClass ? <div className={paddingClass}>{children}</div> : <>{children}</>;
  }
  return <Sheet className={paddingClass}>{children}</Sheet>;
}
