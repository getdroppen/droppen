/*
 * 「添加浏览器或手机」: a phone by the QR code this device shows
 * (`phone-join.tsx`), or any browser by the code it shows itself
 * (`add-device.tsx`), which is all there is where the hub takes no such codes.
 */
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { CircleNotchIcon, QrCodeIcon } from "@phosphor-icons/react";
import type { CloudAccount } from "@/lib/hub/account";
import type { HubLink } from "@/lib/hub/link";
import { cn } from "@/lib/cn";
import { NewBrowserSteps } from "./add-chooser";
import { AddDevice } from "./add-device";
import { PasswordOffer, useNeedsPassword } from "./phone-password";
import { PhoneJoin, usePhoneJoin } from "./phone-join";
import { useMe } from "./plan";
import { quiet } from "./ui";

/** What the page was opened for: `phone`, the QR code, at once; `code`, the code a new device shows (`device`: which). */
export interface AddBrowserAsk {
  mode?: "phone" | "code";
  device?: string;
}

export function AddBrowser({ account, link, ask, onDone, onDevices }: { account: CloudAccount; link: HubLink; ask: AddBrowserAsk; onDone: () => void; onDevices: () => void }) {
  const on = usePhoneJoin(account);
  const me = useMe(account, link);
  const needsPassword = useNeedsPassword(account, link);
  const [way, setWay] = useState<"phone" | "code" | null>(ask.mode === "code" || ask.device ? "code" : null);
  // As first known; from then on only the person — or the hub refusing a code — changes it.
  useEffect(() => {
    if (way === null && on !== undefined) setWay(on === false ? "code" : "phone");
  }, [way, on]);
  const [switchedOff, setSwitchedOff] = useState(false);
  const [asked, setAsked] = useState(ask.mode === "phone");
  if (way === null) return <CircleNotchIcon className="size-4 animate-spin text-faint" />;
  if (way === "phone") {
    return (
      <PhoneJoin
        account={account}
        link={link}
        start={asked}
        onCode={(why) => {
          setWay("code");
          setSwitchedOff(why === "off");
        }}
        onDevices={onDevices}
        onDone={onDone}
      />
    );
  }
  return (
    <>
      {switchedOff && <SwitchedOff />}
      <NewBrowserSteps credentials={me?.view?.credentials} />
      {needsPassword && <PasswordOffer className="border-l border-border-strong pl-3" />}
      <AddDevice account={account} link={link} onDone={onDone} initialMode={ask.mode === "code" ? "code" : undefined} device={ask.device} focusCode />
      {on !== undefined && on !== false && !ask.device && (
        <PhoneInstead
          onPhone={() => {
            setAsked(true);
            setWay("phone");
          }}
        />
      )}
    </>
  );
}

/** Beside the way by an 8-digit code: back to the QR code. */
export function PhoneInstead({ onPhone }: { onPhone: () => void }) {
  const { t } = useTranslation();
  return (
    <button type="button" data-testid="add-browser-phone" className={cn(quiet, "self-start max-md:h-11")} onClick={onPhone}>
      <QrCodeIcon aria-hidden="true" className="size-3.5" />
      {t("For a phone, show a QR code instead")}
    </button>
  );
}

/** A code was asked for, or was out, and the hub takes none (any more): why the page is at the other way now. */
export function SwitchedOff() {
  const { t } = useTranslation();
  return (
    <p role="status" data-testid="phone-join-off" className="text-xs leading-5 text-fg">
      {t("Joining by QR code is not available right now. Nothing was added. Use an 8-digit code instead:")}
    </p>
  );
}
