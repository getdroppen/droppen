import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { type Icon, SquaresFourIcon, UserCircleIcon } from "@phosphor-icons/react";
import { goPublic } from "@/features/landing/route";
import { hubShell } from "@/features/machines/shells";
import { ACCOUNT_PATH, askedPlace, askPassword, askRemoval, browserAsked, DEVICES_PATH, isAccountPath } from "./devices-route";

/**
 * Go to 「我的设备」 — scrolled to the element `anchor` names (the relay
 * picker: `relays`) — from wherever the page is. The device in view goes out
 * of view (`HubShell.select(null)`).
 */
export function openMyDevices(anchor?: string): void {
  if (anchor) askedPlace.set({ anchor });
  hubShell()?.select(null);
  // From the account's settings (no device in view there either): over to the list.
  if (typeof location !== "undefined" && isAccountPath(location.pathname)) goPublic(DEVICES_PATH);
}

/**
 * Go to the account's settings (`/account`) from wherever the page is: the
 * device in view goes out of view, as for 「我的设备」. From the app the
 * address is replaced (as 「设备」 replaces it), from 「我的设备」 a new entry
 * (back returns to the list).
 */
export function openAccount(): void {
  const shell = hubShell();
  const inApp = (shell?.focus.get() ?? null) !== null;
  shell?.select(null);
  goPublic(ACCOUNT_PATH, { replace: inApp });
}

/** Over to the account's settings, with the removal of the passkey whose credential hash is `credHash` open (a join with it was refused). */
export function removePasskeyThere(credHash: string): void {
  askRemoval(credHash);
  openAccount();
}

/** Over to the account's settings, with the password form open; once it is set, on to {@link openAddBrowser}. */
export function setPasswordThere(): void {
  askPassword();
  openAccount();
}

/** How often {@link openAddBrowser} asked, so the page opens afresh each time. */
let asks = 0;

/**
 * Over to 「我的设备」 with 「添加浏览器或手机」 open, from anywhere on the
 * page: on a phone's QR code or a new device's code (`mode`), about the new
 * device `device`, or on what suits this device. Adding it is as ever: its code or QR code, then the
 * fingerprints compared.
 */
export function openAddBrowser(ask: { mode?: "phone" | "code"; device?: string } = {}): void {
  asks += 1;
  browserAsked.set({ n: asks, ...ask });
  openMyDevices();
}

/** A place's name in a sentence, its button's icon before it (never on the line above). */
function Place({ icon: PlaceIcon, children }: { icon: Icon; children?: ReactNode }) {
  return (
    <span className="whitespace-nowrap">
      <PlaceIcon className="mr-0.5 inline size-3.5 align-[-0.1875rem]" />
      {children}
    </span>
  );
}

/**
 * For a text that sends a person to one of the bar's two places (`<Trans
 * components={BAR_PLACES}>`): the name with its button's icon, because on a
 * phone the bar has room for the icon alone, so that is what they look for.
 */
export const BAR_PLACES = {
  devices: <Place icon={SquaresFourIcon} />,
  account: <Place icon={UserCircleIcon} />,
};

/** The bar's way to the account's settings: 「账户」. */
export function AccountButton() {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      data-testid="account-settings"
      onClick={() => openAccount()}
      className="flex h-5 items-center gap-1 rounded-sm px-1.5 text-muted hover:bg-hover hover:text-fg"
      title={t("my account")}
    >
      <UserCircleIcon className="size-3" />
      <span className="max-sm:hidden">{t("my account")}</span>
    </button>
  );
}

/** The bar's way to 「我的设备」: one entry, 「设备」. */
export function DevicesButton() {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      data-testid="my-devices"
      onClick={() => openMyDevices()}
      className="flex h-5 items-center gap-1 rounded-sm px-1.5 text-muted hover:bg-hover hover:text-fg"
      title={t("my devices")}
    >
      <SquaresFourIcon className="size-3" />
      <span className="max-sm:hidden">{t("devices")}</span>
    </button>
  );
}
