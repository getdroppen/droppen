/*
 * Whether the person is on the form, known in this one place. Every way out
 * asks first while something would be lost: the form's own buttons, the
 * browser's back, another page, another device, a reload.
 *
 * The form's questions go one at a time, and nobody leaves from under one.
 * What comes back from the device meanwhile waits for the answer: once it is
 * to leave, nothing more is asked and nothing takes the person anywhere else.
 */
import { useBlocker } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { requestConfirm, type ConfirmOptions } from "@/components/confirm-dialog";
import { useUnsavedState } from "@/lib/unsaved-state";

/** `saving`: on its way to the device, and nobody can say yet how that ends. */
export type Unsaved = "nothing" | "changes" | "saving";

/** Time for the browser to be back on the form's address, after a step back that was not taken. */
const BACK_MS = 100;

export interface LeaveForm {
  /** Whether the person is still on the form, once any question that is open is answered. */
  stays: () => Promise<boolean>;
  /** Ask something of the form's own. Once it was left, it is not asked, and the answer is no. */
  ask: (message: string, options: ConfirmOptions) => Promise<boolean>;
}

export function useLeaveForm(unsaved: Unsaved): LeaveForm {
  const { t } = useTranslation();
  const question = useRef<Promise<boolean> | null>(null);
  const [asking, setAsking] = useState(false);
  /** From the answer on, not only once the next page is there. */
  const left = useRef(false);
  useEffect(() => {
    left.current = false;
    return () => {
      left.current = true;
    };
  }, []);

  const put = async (message: string, options: ConfirmOptions) => {
    question.current = requestConfirm(message, options);
    setAsking(true);
    const yes = await question.current;
    question.current = null;
    setAsking(false);
    return yes;
  };
  const stays = async () => {
    while (question.current) {
      await question.current;
      await new Promise((resolve) => setTimeout(resolve, BACK_MS));
    }
    return !left.current;
  };

  const active = unsaved !== "nothing";
  useUnsavedState("settings-form", active);
  useBlocker({
    shouldBlockFn: async () => {
      if (question.current) return true;
      if (!active) return false;
      const leave = await put(
        unsaved === "saving"
          ? t("It is still being saved. Leave now, and only the list tells how it went.")
          : t("Leave without saving? What you changed here is lost."),
        { danger: true, confirmLabel: t("leave"), cancelLabel: unsaved === "saving" ? t("wait here") : t("keep editing") },
      );
      if (leave) left.current = true;
      return !leave;
    },
    enableBeforeUnload: active,
    disabled: !active && !asking,
  });
  return { stays, ask: async (message, options) => (await stays()) && (await put(message, options)) };
}
