/*
 * Cloud-mode translations in zh-TW (devices, sign-out, host migration and
 * browser key move). Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesZhTW } from "./cloud-devices.zh-TW";
import { signOutZhTW } from "./sign-out.zh-TW";

const translations: Record<string, string> = {
  ...cloudDevicesZhTW,
  ...signOutZhTW,
};

export default translations;
