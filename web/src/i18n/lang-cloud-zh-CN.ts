/*
 * Cloud-mode translations in zh-CN (devices, a phone joining by QR code,
 * sign-out, host migration and browser key move). Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesZhCN } from "./cloud-devices.zh-CN";
import { phoneJoinZhCN } from "./phone-join.zh-CN";
import { signOutZhCN } from "./sign-out.zh-CN";

const translations: Record<string, string> = {
  ...cloudDevicesZhCN,
  ...phoneJoinZhCN,
  ...signOutZhCN,
};

export default translations;
