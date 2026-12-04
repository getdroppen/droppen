/*
 * Cloud-mode translations in zh-TW (devices, sign-out, host migration and
 * browser key move). Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesZhTW } from "./cloud-devices.zh-TW";
import { hostsZhTW } from "./hosts.zh-TW";
import { moveZhTW } from "./move.zh-TW";
import { signOutZhTW } from "./sign-out.zh-TW";

const translations: Record<string, string> = {
  ...cloudDevicesZhTW,
  ...signOutZhTW,
  ...hostsZhTW,
  ...moveZhTW,
};

export default translations;
