import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { UnreadableReason } from "@/lib/e2e";
import type { HeldSession } from "./sign-out";
import { SignOutChoice } from "./sign-out-dialog";
import { Centered, ConfirmAlert, Note, Panel, primary, quiet } from "./ui";

/**
 * This browser's device keys did not come (`reason`), even read again:
 * nothing was replaced, and nothing signs in as a new device unless the
 * person asks — after a question of its own, with a confirm button of its
 * own (a double tap on "use this browser as a new device" cannot reach it)
 * and a way back. When the keys will never open again (`gone`) that is the
 * thing to do, and says so; otherwise trying again is. Exported so the
 * screen can be previewed on its own.
 */
export function KeysUnreadableScreen({
  reason,
  message,
  held,
  onRetry,
  onNewDevice,
}: {
  reason: UnreadableReason;
  message: string;
  held?: HeldSession;
  onRetry: () => void;
  onNewDevice: () => void;
}) {
  const { t } = useTranslation();
  const [confirming, setConfirming] = useState(false);
  const question = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const opened = useRef(false);
  const warning = useId();
  // The question takes the focus (and a screen reader's attention) when it
  // opens; closed again, the focus goes back to the button that opened it.
  useEffect(() => {
    if (confirming) question.current?.focus();
    else if (opened.current) trigger.current?.focus();
    opened.current = confirming;
  }, [confirming]);
  const gone = reason === "gone";
  const ask = (
    <button
      ref={trigger}
      type="button"
      data-testid="keys-new-device"
      data-variant={gone ? "primary" : undefined}
      className={gone ? primary : quiet}
      disabled={confirming}
      aria-expanded={confirming}
      onClick={() => setConfirming(true)}
    >
      {t("use this browser as a new device")}
    </button>
  );
  const retry = (
    <button type="button" data-testid="keys-retry" data-variant={gone ? undefined : "primary"} className={gone ? quiet : primary} onClick={onRetry}>
      {t("try again")}
    </button>
  );
  return (
    <Centered>
      <Panel title={t("this browser could not open its device keys")}>
        <Note tone={gone ? "danger" : "warn"}>
          <p data-testid="keys-unreadable-why" className="text-xs leading-5">
            {reason === "gone"
              ? t(
                  "This browser can no longer open the keys it stored for this device: the key it protects stored keys with has changed, so they will not come back. Use this browser as a new device; the old one then has to be removed in my devices on another device.",
                )
              : reason === "stored"
                ? t(
                    "The keys are still stored in this browser, but it would not hand them back just now. Nothing was replaced: this is often temporary, for example right after the page was reloaded in the background. Try again.",
                  )
                : t("This browser's storage did not answer when its device keys were read. Nothing was replaced: try again in a moment.")}
          </p>
          <div data-signal="keys-unreadable" className="font-mono text-2xs break-words text-faint">{message}</div>
        </Note>
        <div className="flex flex-wrap gap-2">
          {gone ? ask : retry}
          {gone ? retry : ask}
          <SignOutChoice held={held}>
            {(ask) => (
              <button type="button" className={quiet} onClick={ask}>
                {t("sign out")}
              </button>
            )}
          </SignOutChoice>
        </div>
        {confirming && (
          <ConfirmAlert
            ref={question}
            ariaLabel={t("use this browser as a new device")}
            ariaDescribedBy={warning}
            tabIndex={-1}
            testId="keys-new-device-confirm"
            tone="danger"
            className="outline-none"
            confirmTestId="keys-new-device-confirm-button"
            confirmLabel={t("replace the keys and sign in as a new device")}
            onConfirm={onNewDevice}
            onCancel={() => setConfirming(false)}
          >
            <p id={warning} className="text-xs leading-5 text-danger">
              {t(
                "Signing in as a new device replaces these keys for good: this browser then has to be paired again, and its old device must be removed in my devices on another device.",
              )}
            </p>
          </ConfirmAlert>
        )}
      </Panel>
    </Centered>
  );
}
