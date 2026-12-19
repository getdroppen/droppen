import { ArchiveIcon, DotsThreeIcon, CircleNotchIcon, PencilSimpleIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";

/** Low-frequency actions share one slot; search and pin remain directly accessible. */
export function SessionActionsMenu({
  onRename,
  onArchive,
  archiving,
}: {
  onRename: () => void;
  onArchive?: () => void;
  archiving: boolean;
}) {
  const { t } = useTranslation();
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        title={t("session actions")}
        aria-label={t("session actions")}
        className="flex size-6 shrink-0 items-center justify-center rounded text-muted hover:bg-hover hover:text-fg pointer-coarse:-mx-1 pointer-coarse:size-9 pointer-coarse:focus-visible:-outline-offset-2"
      >
        {archiving ? <CircleNotchIcon className="size-3.5 animate-spin" /> : <DotsThreeIcon className="size-3.5" />}
      </DropdownMenuTrigger>
      <DropdownMenuContent side="bottom" align="end" sideOffset={4} className="min-w-44 max-w-[calc(100vw-2rem)]">
        <DropdownMenuItem onClick={onRename} className="gap-2">
          <PencilSimpleIcon className="size-3.5" />
          {t("rename session")}
        </DropdownMenuItem>
        {onArchive && (
          <DropdownMenuItem
            disabled={archiving}
            onClick={onArchive}
            data-signal="failed"
            className="gap-2 text-danger data-[disabled]:pointer-events-none data-[disabled]:text-danger data-[disabled]:opacity-40"
          >
            <ArchiveIcon className="size-3.5" />
            {t("archive session")}
          </DropdownMenuItem>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
