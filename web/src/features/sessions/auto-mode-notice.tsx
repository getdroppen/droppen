/*
 * What stands over the composer after a turn that failed once auto mode could
 * not check its tool calls: why, and the way to another mode. A session a
 * scheduled task started has two modes to change, its own and the task's.
 */
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { useSchedulesOnce } from "@/features/schedule/approval-model";
import { useOpenEditor } from "@/features/schedule/editor/use-open-editor";
import type { useComposerChoice } from "@/features/sessions/composer-controls";
import { cn } from "@/lib/cn";
import { runsInAutoMode, uncheckedText } from "./auto-mode-failure";

type SessionMode = Pick<
  ReturnType<typeof useComposerChoice>,
  "activePermission" | "setSessionPermission" | "permissionLoading" | "permissionSaving" | "permissionSaveError"
>;

export function AutoModeNotice({
  source,
  id,
  choice,
}: {
  source: components["schemas"]["Source"];
  id: string;
  /** Null where the session takes no message. */
  choice: SessionMode | null;
}) {
  const { t } = useTranslation();
  const { data } = useSchedulesOnce();
  const openEditor = useOpenEditor();
  const task =
    data?.status === "ok"
      ? data.schedules.find((schedule) => schedule.lastRun?.sessionRef === `${source}/${id}` && runsInAutoMode(schedule))
      : undefined;
  return (
    <div
      data-auto-mode-notice=""
      data-signal="failed"
      className="flex flex-col gap-0.5 border-t border-border px-4 py-1 font-mono text-2xs leading-4 text-danger shadow-[inset_2px_0_0_var(--color-danger)] max-md:gap-2 max-md:py-2 pointer-coarse:gap-2 pointer-coarse:py-2"
    >
      <p className="wrap-anywhere">{uncheckedText(t)}</p>
      {choice && !choice.permissionLoading && <ModeOfSession choice={choice} />}
      {task && (
        <p className="wrap-anywhere text-fg">
          {t("A scheduled task started this session. Change the permission under the task's prompt too:")}{" "}
          <NoticeButton onClick={() => openEditor({ kind: "edit", id: task.id })}>{t("edit task")}</NoticeButton>
        </p>
      )}
    </div>
  );
}

/** The session's own mode: the offer to change it, and what became of the change. */
function ModeOfSession({ choice }: { choice: SessionMode }) {
  const { t } = useTranslation();
  const { activePermission, permissionSaving, permissionSaveError } = choice;
  // A pick is shown as made before the server has it: not said to be until then.
  // A session that left `auto` some other way needs no word of a change that failed.
  const offered = activePermission === "auto" || permissionSaving;
  return (
    <>
      {offered && permissionSaveError && (
        <p role="alert" data-permission-save-error="" className="wrap-anywhere">
          {t("The permission was not changed and is still {{mode}}: {{reason}}", {
            mode: activePermission,
            reason: permissionSaveError,
          })}
        </p>
      )}
      {offered ? (
        <p className="wrap-anywhere text-fg">
          {t("acceptEdits works without that check, but stops and waits whenever a command needs your approval:")}{" "}
          <NoticeButton disabled={permissionSaving} onClick={() => choice.setSessionPermission("acceptEdits")}>
            {permissionSaving ? t("saving…") : t("use acceptEdits")}
          </NoticeButton>
        </p>
      ) : (
        <p role="status" className="wrap-anywhere text-fg">
          {t("The permission is now {{mode}}. Ask it to try again.", { mode: activePermission })}
        </p>
      )}
    </>
  );
}

/** A word in the line to press; on a phone or under a finger, a button below it. */
function NoticeButton({ onClick, disabled, children }: { onClick: () => void; disabled?: boolean; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      className={cn(
        "underline decoration-border-strong underline-offset-2 hover:decoration-fg disabled:text-muted disabled:no-underline",
        "max-md:mt-1.5 max-md:flex max-md:h-11 max-md:items-center max-md:rounded-sm max-md:border max-md:border-border-strong max-md:bg-bg max-md:px-4 max-md:font-sans max-md:text-xs max-md:font-medium max-md:no-underline max-md:hover:bg-hover",
        "pointer-coarse:mt-1.5 pointer-coarse:flex pointer-coarse:h-11 pointer-coarse:items-center pointer-coarse:rounded-sm pointer-coarse:border pointer-coarse:border-border-strong pointer-coarse:bg-bg pointer-coarse:px-4 pointer-coarse:font-sans pointer-coarse:text-xs pointer-coarse:font-medium pointer-coarse:no-underline pointer-coarse:hover:bg-hover",
      )}
    >
      {children}
    </button>
  );
}
