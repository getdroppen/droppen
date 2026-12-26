import type { MouseEvent, RefObject, SVGProps } from "react";
import { ArrowRightIcon, CaretDownIcon, CheckIcon, GlobeIcon, WindowsLogoIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { cn } from "@/lib/cn";
import { AppleMark, LinuxMark } from "./brand-marks";
import { DOWNLOAD_PATH } from "./route";

/**
 * The systems Droppen runs on: one list, so the hero's split download button
 * (`release-files.tsx`), the download page's and its platform menu cannot
 * drift apart.
 */
export const PLATFORMS = ["macos", "linux", "windows"] as const;
export type Platform = (typeof PLATFORMS)[number];

/** How each platform is distributed today: direct macOS download, GitHub release Linux desktop + CLI, or CLI only (WSL). */
const APP_BUILD: Record<Platform, "current" | "release" | "cli"> = { macos: "current", linux: "release", windows: "cli" };
const MENU_LABELS: Record<Platform, string> = { macos: "macOS", linux: "Linux", windows: "Windows" };

const MENU_NOTES: Record<Platform, string> = {
  macos: "macOS 13 or later",
  linux: "Desktop app & command line",
  windows: "Command line",
};

const MENU_ITEM = "gap-2.5 py-2 text-left text-sm";

/** The platform's mark: Apple, Linux and GitHub come from Simple Icons; Windows from Phosphor. */
export function PlatformMark({ os, className, ...props }: { os: Platform } & SVGProps<SVGSVGElement>) {
  if (os === "macos") return <AppleMark className={className} {...props} />;
  if (os === "linux") return <LinuxMark className={className} {...props} />;
  return <WindowsLogoIcon aria-hidden="true" className={className} {...props} weight="fill" />;
}

function jumpToSection(id: string, onSelect?: () => void) {
  return (event: MouseEvent<HTMLAnchorElement>) => {
    const section = document.getElementById(id);
    if (!section) return;
    event.preventDefault();
    onSelect?.();
    section.scrollIntoView();
    history.replaceState(null, "", `#${id}`);
  };
}

/**
 * The caret half of the segmented download button: macOS has the primary direct
 * download, Linux opens the Linux section (which links the desktop AppImage/.deb
 * alongside the command-line install), Windows opens the WSL command-line steps,
 * and the browser needs nothing installed.
 *
 * `anchor` is the whole control, not the caret: the list then opens from the
 * button's left edge instead of hanging under the narrow caret segment.
 */
export function PlatformMenu({
  anchor,
  onSelectPlatform,
}: {
  anchor?: RefObject<HTMLDivElement | null>;
  onSelectPlatform?: (platform: Platform) => void;
}) {
  const { t } = useTranslation();
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        aria-label={t("Other platforms")}
        data-testid="platform-menu-trigger"
        className="group flex min-h-9 shrink-0 items-center justify-center rounded-r-sm border border-fg border-l-bg/25 bg-fg px-2.5 text-bg transition-colors hover:bg-fg/85 data-[popup-open]:bg-fg/85"
      >
        <CaretDownIcon aria-hidden="true" className="size-4 transition-transform duration-150 group-data-[popup-open]:rotate-180" />
      </DropdownMenuTrigger>
      <DropdownMenuContent side="bottom" align="start" sideOffset={4} anchor={anchor} data-testid="platform-menu" className="w-60">
        {PLATFORMS.map((id) => {
          const current = APP_BUILD[id] === "current";
          const note = MENU_NOTES[id];
          if (current) {
            return (
              <DropdownMenuItem key={id} data-testid={`hero-os-${id}`} className={cn(MENU_ITEM, "items-start")}>
                <PlatformMark os={id} className="mt-0.5 size-4 shrink-0" />
                <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span className="truncate font-medium">{t(MENU_LABELS[id])}</span>
                  <span className="text-xs leading-4 text-muted">{t(note)}</span>
                </span>
                <CheckIcon aria-hidden="true" className="mt-0.5 size-3.5 shrink-0" />
              </DropdownMenuItem>
            );
          }
          return (
            <DropdownMenuItem
              key={id}
              render={<a href={`${DOWNLOAD_PATH}?os=${id}#server`} onClick={jumpToSection("server", onSelectPlatform ? () => onSelectPlatform(id) : undefined)} />}
              data-testid={`hero-os-${id}`}
              className={cn(MENU_ITEM, "items-start")}
            >
              <PlatformMark os={id} className="mt-0.5 size-4 shrink-0" />
              <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="truncate">{t(MENU_LABELS[id])}</span>
                <span className="text-xs leading-4 text-muted">{t(note)}</span>
              </span>
              <ArrowRightIcon aria-hidden="true" className="mt-0.5 size-3.5 shrink-0 text-muted" />
            </DropdownMenuItem>
          );
        })}
        <DropdownMenuItem
          render={<a href={`${DOWNLOAD_PATH}#browser`} onClick={jumpToSection("browser")} />}
          data-testid="hero-browser"
          className={cn(MENU_ITEM, "border-t border-border")}
        >
          <GlobeIcon aria-hidden="true" className="size-4 shrink-0" />
          <span className="flex-1 font-medium">{t("Browser")}</span>
          <ArrowRightIcon aria-hidden="true" className="size-3.5 shrink-0" />
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
