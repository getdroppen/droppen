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

/** Returns how the form itself goes once it is saved: not past a question that is still open. */
export function useLeaveForm(unsaved: Unsaved): (go: () => void) => void {
  const { t } = useTranslation();
  const asking = useRef(false);
  const waiting = useRef<(() => void) | null>(null);
  const active = unsaved !== "nothing";
  useUnsavedState("settings-form", active);
  useBlocker({
    shouldBlockFn: async () => {
      if (asking.current) return true;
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
      return !leave;
    },
    enableBeforeUnload: active,
    disabled: !active,
  });
  return (go) => {
    if (asking.current) waiting.current = go;
    else go();
  };
}
