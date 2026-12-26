/*
 * What stands over the composer after a turn that failed because auto mode
 * could not check its tool calls: why, and the way to another mode. A session
 * a scheduled task started has two modes to change, its own and the task's.
 */
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { useSchedulesOnce } from "@/features/schedule/approval-model";
import { useOpenEditor } from "@/features/schedule/editor/use-open-editor";
import { runsInAutoMode, uncheckedText } from "./auto-mode-failure";

export function AutoModeNotice({
  source,
  id,
  permission,
  onPermission,
}: {
  source: components["schemas"]["Source"];
  id: string;
  /** What the next message goes in with, as the composer has it. */
  permission: string;
  /** Null where the session takes no message. */
  onPermission: ((permission: string) => void) | null;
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
      className="flex flex-col gap-0.5 border-t border-border px-4 py-1 font-mono text-2xs leading-4 text-danger shadow-[inset_2px_0_0_var(--color-danger)]"
    >
      <p className="wrap-anywhere">{uncheckedText(t)}</p>
      {onPermission && (
        <p className="wrap-anywhere text-fg">
          {permission === "auto" ? (
            <>
              {t("acceptEdits works without that check, but stops and waits whenever a command needs your approval:")}{" "}
              <TextButton onClick={() => onPermission("acceptEdits")}>{t("use acceptEdits")}</TextButton>
            </>
          ) : (
            t("The permission is now {{mode}}. Ask it to try again.", { mode: permission })
          )}
        </p>
      )}
      {task && (
        <p className="wrap-anywhere text-fg">
          {t("A scheduled task started this session. Change the permission under the task's prompt too:")}{" "}
          <TextButton onClick={() => openEditor({ kind: "edit", id: task.id })}>{t("edit task")}</TextButton>
        </p>
      )}
    </div>
  );
}

/** A word in the line to press: 44px to the finger, one line to the eye. */
function TextButton({ onClick, children }: { onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="inline-flex min-w-11 items-center justify-center underline decoration-border-strong underline-offset-2 hover:decoration-fg pointer-coarse:-my-3.5 pointer-coarse:min-h-11"
    >
      {children}
    </button>
  );
}
