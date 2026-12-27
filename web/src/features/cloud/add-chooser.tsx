import type { TFunction } from "i18next";
import { ArrowLeftIcon, ArrowRightIcon, DevicesIcon, HardDrivesIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";
import { type CredentialsView, passkeyOnly } from "@/lib/hub/api";
import { appHost } from "@/lib/hub/hosts";
import { quiet } from "./ui";

/*
 * 「添加设备」, before anything is paired: which kind of device, and for a
 * browser or phone the steps in the order they are done. `devices.tsx` holds
 * the panel these open in, `add-device.tsx` the pairing.
 */

/** The head of an add flow: what is being added, and the way back to the choice. */
export function AddHead({ title, onBack }: { title: string; onBack: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="flex h-12 items-center gap-3 border-b border-border px-6 max-md:px-4">
      <button type="button" onClick={onBack} title={t("back")} aria-label={t("back")} className="flex size-6 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg pointer-coarse:size-9">
        <ArrowLeftIcon className="size-3.5" />
      </button>
      <h2 className="text-base leading-6 font-semibold text-fg">{title}</h2>
    </div>
  );
}

/**
 * Letting a browser or phone in, in the order it is done, the new device's
 * side first — and what to sign in there with, by what the account has
 * (`credentials`; not known: either way).
 */
function newBrowserSteps(credentials: CredentialsView | null | undefined, t: TFunction): string[] {
  const vars = { app: appHost() };
  return [
    passkeyOnly(credentials)
      ? t("On the new device, open {{app}} and sign in to this account with your passkey. If your passkey is not on it, set a password here first.", vars)
      : credentials?.passkeys === 0
        ? t("On the new device, open {{app}} and sign in to this account with your e-mail and password.", vars)
        : t("On the new device, open {{app}} and sign in to this account with your e-mail and password, or your passkey.", vars),
    t("It then shows an 8-digit code, or a QR code."),
    t("Back here, type the code or scan the QR code. Check that both devices show the same fingerprint, then add it."),
  ];
}

/** {@link newBrowserSteps}, numbered. In spans: a choice's card is a button, which holds no list. */
export function NewBrowserSteps({ credentials, inButton = false }: { credentials: CredentialsView | null | undefined; inButton?: boolean }) {
  const { t } = useTranslation();
  const List = inButton ? "span" : "ol";
  const Item = inButton ? "span" : "li";
  return (
    <List data-testid="new-browser-steps" className="flex flex-col gap-1">
      {newBrowserSteps(credentials, t).map((step, i) => (
        <Item key={step} className="flex gap-2 text-xs leading-5 text-muted">
          <span className="shrink-0 font-mono text-2xs leading-5 text-faint tabular-nums">{i + 1}.</span>
          <span className="min-w-0">{step}</span>
        </Item>
      ))}
    </List>
  );
}

/** 「添加设备」: a browser or phone (paired from here), or a device that runs AI (its guide). */
export function AddChooser({ credentials, phoneJoin = false, onPick, onCancel }: { credentials?: CredentialsView | null; /** A phone may join by a QR code shown here (`phone-join.tsx`). */ phoneJoin?: boolean; onPick: (kind: "addBrowser" | "addComputer") => void; onCancel: () => void }) {
  const { t } = useTranslation();
  const choices = [
    { kind: "addBrowser" as const, testId: "add-browser", Icon: DevicesIcon, title: t("a browser or phone"), body: phoneJoin ? t("A phone scans a QR code you show here: nothing to type on it. Any other browser signs in and shows an 8-digit code.") : <NewBrowserSteps credentials={credentials} inButton /> },
    { kind: "addComputer" as const, testId: "add-computer", Icon: HardDrivesIcon, title: t("a device that runs AI"), body: t("The device your AI CLIs run on, with Droppen installed: your sessions run there, and you open it from here.") },
  ];
  return (
    <section data-testid="add-chooser">
      <div className="flex h-12 items-center justify-between gap-3 border-b border-border px-6 max-md:px-4">
        <h2 className="text-base leading-6 font-semibold text-fg">{t("add a device")}</h2>
        <button type="button" className={cn(quiet, "h-7 px-2")} onClick={onCancel}>
          {t("cancel")}
        </button>
      </div>
      {/* Two cards side by side (stacked on a phone), not two halves of a ruled band. */}
      <div className="grid grid-cols-2 gap-3 px-6 py-4 max-md:grid-cols-1 max-md:gap-2 max-md:px-4">
        {choices.map(({ kind, testId, Icon, title, body }) => (
          <button
            key={kind}
            type="button"
            data-testid={testId}
            onClick={() => onPick(kind)}
            className="group flex items-start gap-3 rounded-md border border-border p-4 text-left hover:bg-hover"
          >
            <Icon aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-muted group-hover:text-fg" />
            <span className="flex min-w-0 flex-1 flex-col gap-1">
              <span className="text-[13px] font-medium text-fg">{title}</span>
              <span className="text-xs leading-5 text-muted">{body}</span>
            </span>
            <ArrowRightIcon aria-hidden="true" className="mt-0.5 size-3.5 shrink-0 text-faint group-hover:text-fg" />
          </button>
        ))}
      </div>
    </section>
  );
}
