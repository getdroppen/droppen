/*
 * Every way out of the form asks first while something would be lost: its own
 * buttons, the browser's back, another page, another device, a reload.
 */
import { useBlocker } from "@tanstack/react-router";
import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { requestConfirm } from "@/components/confirm-dialog";
import { useUnsavedState } from "@/lib/unsaved-state";

/** `saving`: on its way to the device, and nobody can say yet how that ends. */
export type Unsaved = "nothing" | "changes" | "saving";

/** Time for the browser to be back on the form's address, after a step back that was not taken. */
const BACK_MS = 100;

export interface LeaveForm {
  /** Where the form goes once it is saved: not past a question that is still open. */
  saved: (go: () => void) => void;
  /** A way out that is no navigation, such as the close button of a dialog: `go`, once it is agreed to. */
  close: (go: () => void) => Promise<void>;
}

export function useLeaveForm(unsaved: Unsaved): LeaveForm {
  const { t } = useTranslation();
  const asking = useRef(false);
  const waiting = useRef<(() => void) | null>(null);
  const closing = useRef(false);
  const active = unsaved !== "nothing";
  useUnsavedState("settings-form", active);
  const agreed = async () => {
    if (asking.current) return false;
    asking.current = true;
    const leave = await requestConfirm(
      unsaved === "saving"
        ? t("It is still being saved. Leave now, and only the list tells how it went.")
        : t("Leave without saving? What you changed here is lost."),
      { danger: true, confirmLabel: t("leave"), cancelLabel: unsaved === "saving" ? t("wait here") : t("keep editing") },
    );
    asking.current = false;
    // Saved while it was asked: where the person goes comes before where the form goes.
    const go = waiting.current;
    waiting.current = null;
    if (!leave && go) setTimeout(go, BACK_MS);
    return leave;
  };
  useBlocker({ shouldBlockFn: async () => !(await agreed()), enableBeforeUnload: active, disabled: !active });
  return {
    saved: (go) => {
      if (asking.current) waiting.current = go;
      else go();
    },
    close: async (go) => {
      // The press that answers may reach what is under the question as well: that is no second one.
      if (closing.current) return;
      closing.current = true;
      const sure = !active || (await agreed());
      setTimeout(() => {
        closing.current = false;
      });
      if (sure) go();
    },
  };
}
