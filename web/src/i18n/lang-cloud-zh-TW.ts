/*
 * Cloud-mode translations in zh-TW (devices, a phone joining by QR code,
 * signing in by e-mail, sign-out, host migration and browser key move).
 * Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesZhTW } from "./cloud-devices.zh-TW";
import { emailSignInZhTW } from "./email-sign-in.zh-TW";
import { phoneJoinZhTW } from "./phone-join.zh-TW";
import { signOutZhTW } from "./sign-out.zh-TW";

const translations: Record<string, string> = {
  ...cloudDevicesZhTW,
  ...emailSignInZhTW,
  ...phoneJoinZhTW,
  ...signOutZhTW,
};

export default translations;
