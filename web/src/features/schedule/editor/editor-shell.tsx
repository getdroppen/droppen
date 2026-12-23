/*
 * What a schedule form stands in, whatever the task does: the sub-page of the
 * settings with the way back on top, the buttons that stay at the bottom, and
 * the question asked before what was filled in is lost.
 */
import { CaretLeftIcon } from "@phosphor-icons/react";
import { useRef, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { requestConfirm } from "@/components/confirm-dialog";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { cn } from "@/lib/cn";
import { useUnsavedState } from "@/lib/unsaved-state";

/** The settings page's column. */
const COLUMN = "mx-auto w-full max-w-3xl";

/** Away from a form: what was filled in is kept nowhere, so it is asked first. `dirty`: there is something to lose. */
export function useLeaveForm(dirty: boolean): (go: () => void) => Promise<void> {
  const { t } = useTranslation();
  const asking = useRef(false);
  useUnsavedState("settings-form", dirty);
  return async (go) => {
    if (!dirty) return go();
    // The press that answers may reach what is under the question as well: that is no second one.
    if (asking.current) return;
    asking.current = true;
    const sure = await requestConfirm(t("Leave without saving? What you changed here is lost."), {
      danger: true,
      confirmLabel: t("leave"),
      cancelLabel: t("keep editing"),
    });
    setTimeout(() => {
      asking.current = false;
    });
    if (sure) go();
  };
}

export function EditorPage({
  title,
  onBack,
  footer,
  className,
  columnClassName,
  children,
  ...props
}: Omit<React.ComponentProps<"div">, "title"> & {
  title: string;
  onBack: () => void;
  footer: ReactNode;
  /** For the part that scrolls. */
  className?: string;
  columnClassName?: string;
}) {
  const { t } = useTranslation();
  return (
    <div {...props} className="flex min-h-0 flex-1 flex-col">
      <header className="shrink-0 border-b border-border px-3 max-md:px-1 md:px-6">
        <div className={`${COLUMN} flex h-11 items-center gap-1`}>
          <button
            type="button"
            data-schedule-back=""
            aria-label={t("back to scheduled tasks")}
            onClick={onBack}
            className="flex h-8 min-w-8 shrink-0 items-center gap-1 rounded-sm text-ui text-muted hover:bg-hover hover:text-fg max-md:size-11 max-md:justify-center md:-ml-1.5 md:px-1.5"
          >
            <CaretLeftIcon aria-hidden="true" className="size-4 shrink-0" />
            <span className="first-letter:uppercase max-md:hidden">{t("scheduled tasks")}</span>
          </button>
          <span aria-hidden="true" className="mr-1.5 text-faint max-md:hidden">
            /
          </span>
          <h1 className="min-w-0 truncate text-sm font-semibold text-fg first-letter:uppercase max-md:text-[15px]">{title}</h1>
        </div>
      </header>

      <div
        data-settings-page=""
        className={cn("min-h-0 flex-1 overflow-y-auto px-3 py-4 [scrollbar-gutter:stable_both-edges] md:px-6 md:py-6", className)}
      >
        <div data-settings-column="" className={cn(COLUMN, "flex flex-col gap-6", columnClassName)}>
          {children}
        </div>
      </div>

      <footer data-schedule-footer="" className="pb-safe shrink-0 border-t border-border bg-panel px-3 md:px-6">
        <div className={`${COLUMN} flex flex-col gap-2 py-2 md:py-3`}>{footer}</div>
      </footer>
    </div>
  );
}

/** Cancel and save, with what is still missing beside them. */
export function EditorButtons({
  note,
  canSave,
  saving,
  onCancel,
  onSave,
}: {
  note: ReactNode;
  canSave: boolean;
  saving: boolean;
  onCancel: () => void;
  onSave: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center gap-2">
      <p data-schedule-lacks="" className="min-w-0 flex-1 text-xs leading-[18px] text-muted">
        {note}
      </p>
      <Button variant="secondary" onClick={onCancel} className="h-8 px-4 max-md:h-11 max-md:px-5">
        {t("cancel")}
      </Button>
      <Button variant="primary" data-schedule-save="" disabled={!canSave} onClick={onSave} className="h-8 px-4 max-md:h-11 max-md:px-5">
        {saving && <Spinner />}
        {t("save")}
      </Button>
    </div>
  );
}
