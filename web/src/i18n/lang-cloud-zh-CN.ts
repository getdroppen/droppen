/*
 * Cloud-mode translations in zh-CN (devices, signing in by e-mail, sign-out, host migration and
 * browser key move). Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesZhCN } from "./cloud-devices.zh-CN";
import { emailSignInZhCN } from "./email-sign-in.zh-CN";
import { signOutZhCN } from "./sign-out.zh-CN";

const translations: Record<string, string> = {
  ...cloudDevicesZhCN,
  ...emailSignInZhCN,
  ...signOutZhCN,
};

export default translations;
