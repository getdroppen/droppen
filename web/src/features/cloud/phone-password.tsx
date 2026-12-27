/*
 * The way in for a device that does not hold the account's passkey: an
 * account made with a passkey has no password until one is set, so a phone
 * the passkey does not sync to has nothing to sign in with. Every place that
 * sends a person to that phone (the sign-in window's 「下一步」,
 * `features/link/link-popup.tsx`; 「我的设备」 and its 「添加浏览器或手机」,
 * `devices.tsx`) offers to set one here first — one click to the form in the
 * account's settings, and from there on to adding the device.
 *
 * Shown only while the account has no password (`/v1/me` `credentials`), on a
 * device that can set one: a full device whose browser does passkeys (the hub
 * asks for one of the account's before it takes a first password). And, as a
 * hint, only where the hub takes no join codes: with one, a phone needs no
 * password at all (`phone-join.tsx`).
 */
import type { MouseEvent } from "react";
import { useTranslation } from "react-i18next";
import { PasswordIcon, XIcon } from "@phosphor-icons/react";
import { cn } from "@/lib/cn";
import type { CloudAccount } from "@/lib/hub/account";
import { passkeyOnly } from "@/lib/hub/api";
import type { HubLink } from "@/lib/hub/link";
import { pageCredentials } from "@/lib/hub/passkey";
import { setPasswordThere } from "./devices-nav";
import { isPhone } from "./is-phone";
import { dismissHint, useHint } from "./onboarding";
import { usePhoneJoin } from "./phone-join";
import { useMe } from "./plan";
import { secondary } from "./ui";

/** Whether `account` signs in with passkeys alone and a password can be set from this browser. */
export function useNeedsPassword(account: CloudAccount, link: HubLink): boolean {
  const me = useMe(account, link);
  return account.standing === "active" && account.isAdmin && passkeyOnly(me?.view?.credentials) && pageCredentials() !== null;
}

/**
 * Why, and the button: straight to the settings, or a link to them (`href`)
 * from a window that is not the app's. `row`: beside each other where there
 * is room, as the page's other hints; else one under the other.
 */
export function PasswordOffer({
  href,
  onClick,
  row = false,
  className,
}: {
  href?: string;
  onClick?: (event: MouseEvent<HTMLAnchorElement>) => void;
  row?: boolean;
  className?: string;
}) {
  const { t } = useTranslation();
  // On the phone itself, what lacks the passkey is another device.
  const phone = isPhone();
  const label = (
    <>
      <PasswordIcon className="size-3.5 shrink-0" />
      {phone ? t("set a password for your other devices") : t("set a password for your phone")}
    </>
  );
  const button = cn(secondary, "h-auto min-h-9 py-1.5 text-center max-md:min-h-11 max-md:w-full", row && "md:ml-auto md:h-7 md:min-h-0 md:shrink-0 md:px-2.5 md:py-0");
  return (
    <div data-testid="password-offer" className={cn("flex flex-col items-start gap-2.5", row && "md:flex-row md:items-center md:gap-6", className)}>
      <p className={cn("text-xs leading-5 text-muted", row && "md:max-w-3xl")}>
        {phone
          ? t("You sign in with a passkey only. Your other devices may have it already if they use the same iCloud or Google account. If not, set a password here first, and sign in there with your e-mail and that password.")
          : t("You sign in with a passkey only. Your phone may have it already if it uses the same iCloud or Google account as this device. If not, set a password here first, and sign in there with your e-mail and that password.")}
      </p>
      {href ? (
        <a href={href} data-testid="password-offer-set" className={button} onClick={onClick}>
          {label}
        </a>
      ) : (
        <button type="button" data-testid="password-offer-set" className={button} onClick={() => setPasswordThere()}>
          {label}
        </button>
      )}
    </div>
  );
}

/** The offer on 「我的设备」, until the account has a password or the person puts it away. */
export function PasswordHint({ account, link, className }: { account: CloudAccount; link: HubLink; className?: string }) {
  const { t } = useTranslation();
  const open = useHint("phone-password", account.account);
  const needed = useNeedsPassword(account, link);
  const byCode = usePhoneJoin(account);
  if (!open || !needed || byCode !== false) return null;
  return (
    <div data-testid="password-hint" className={cn("flex items-start gap-3 px-6 md:items-center max-md:px-4", className)}>
      <PasswordOffer row className="min-w-0 flex-1" />
      <button
        type="button"
        data-testid="password-hint-dismiss"
        aria-label={t("dismiss")}
        title={t("dismiss")}
        onClick={() => dismissHint("phone-password", account.account)}
        className="flex size-5 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg pointer-coarse:size-9"
      >
        <XIcon className="size-3" />
      </button>
    </div>
  );
}
