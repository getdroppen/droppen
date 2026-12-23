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
import { useCallback, useEffect, useRef, useState } from "react";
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
  /** A way out that is no navigation, such as closing a dialog: `go`, once it is agreed to. */
  close: (go: () => void) => Promise<void>;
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

  const put = useCallback(async (message: string, options: ConfirmOptions) => {
    const asked = requestConfirm(message, options);
    question.current = asked;
    setAsking(true);
    const yes = await asked;
    // Unless another came to wait behind it.
    if (question.current === asked) {
      question.current = null;
      setAsking(false);
    }
    return yes;
  }, []);
  const stays = useCallback(async () => {
    while (question.current) {
      await question.current;
      await new Promise((resolve) => setTimeout(resolve, BACK_MS));
    }
    return !left.current;
  }, []);
  const ask = useCallback(async (message: string, options: ConfirmOptions) => (await stays()) && (await put(message, options)), [put, stays]);

  const active = unsaved !== "nothing";
  useUnsavedState("settings-form", active);
  const mayLeave = async () => {
    if (question.current) return false;
    if (!active) return true;
    const leave = await put(
      unsaved === "saving"
        ? t("It is still being saved. Leave now, and only the list tells how it went.")
        : t("Leave without saving? What you changed here is lost."),
      { danger: true, confirmLabel: t("leave"), cancelLabel: unsaved === "saving" ? t("wait here") : t("keep editing") },
    );
    if (leave) left.current = true;
    return leave;
  };
  useBlocker({ shouldBlockFn: async () => !(await mayLeave()), enableBeforeUnload: active, disabled: !active && !asking });
  const closing = useRef(false);
  return {
    stays,
    ask,
    close: async (go) => {
      // The press that answers may reach what is under the question as well: that is no second one.
      if (closing.current) return;
      closing.current = true;
      const leave = await mayLeave();
      setTimeout(() => {
        closing.current = false;
      });
      if (leave) go();
    },
  };
}
