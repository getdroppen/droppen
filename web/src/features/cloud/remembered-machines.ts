/*
 * What this browser remembers of an account's devices from one load to the
 * next (`HubShell`): the device last in view, and its copy of the main device.
 * Nothing is remembered for an account that stopped on this page (`gate`: a
 * sign-out, a refusal, another account signed in), however late the shell
 * asks.
 */
import type { Gate } from "@/lib/hub/account/gate";

const selectedKey = (account: string) => `rh.hub.machine.${account}`;
/** This browser's copy of the account's main device (the hub keeps the account's own: `HubShell`). */
const mainKey = (account: string) => `rh.hub.home.${account}`;

/** The machine this browser last had in view, for `account`. */
export function selectedMachine(account: string): string | null {
  try {
    return localStorage.getItem(selectedKey(account));
  } catch {
    return null;
  }
}

/** Remember `machine` as the one in view for `account` (`null`: none): not once the account stopped. */
export function rememberSelected(account: string, machine: string | null, gate?: Pick<Gate, "stopped">): void {
  if (gate?.stopped) return;
  try {
    if (machine) localStorage.setItem(selectedKey(account), machine);
    else localStorage.removeItem(selectedKey(account));
  } catch {
    // nothing to remember it in: the next load lands on the list
  }
}

/**
 * The main device this browser keeps `account`'s screens on (§6.5 「主设备」),
 * once there is one: its copy of the account's, from the hub, or what it chose
 * itself while the hub could not say.
 */
export function mainMachine(account: string): string | null {
  try {
    return localStorage.getItem(mainKey(account));
  } catch {
    return null;
  }
}

/** Remember `machine` as `account`'s main device on this browser: not once the account stopped. */
export function rememberMain(account: string, machine: string, gate?: Pick<Gate, "stopped">): void {
  if (gate?.stopped) return;
  try {
    localStorage.setItem(mainKey(account), machine);
  } catch {
    // nothing to remember it in: the next load derives it again
  }
}
