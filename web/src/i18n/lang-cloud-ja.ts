/*
 * Cloud-mode translations in ja (devices, sign-out, host migration and
 * browser key move). Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesJa } from "./cloud-devices.ja";
import { hostsJa } from "./hosts.ja";
import { moveJa } from "./move.ja";
import { signOutJa } from "./sign-out.ja";

const translations: Record<string, string> = {
  ...cloudDevicesJa,
  ...signOutJa,
  ...hostsJa,
  ...moveJa,
};

export default translations;
