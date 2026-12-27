/*
 * Cloud-mode translations in zh-CN (devices, a phone joining by QR code,
 * signing in by e-mail, sign-out, host migration and browser key move).
 * Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesZhCN } from "./cloud-devices.zh-CN";
import { emailSignInZhCN } from "./email-sign-in.zh-CN";
import { phoneJoinZhCN } from "./phone-join.zh-CN";
import { signOutZhCN } from "./sign-out.zh-CN";

const translations: Record<string, string> = {
  ...cloudDevicesZhCN,
  ...emailSignInZhCN,
  ...phoneJoinZhCN,
  ...signOutZhCN,
};

export default translations;
