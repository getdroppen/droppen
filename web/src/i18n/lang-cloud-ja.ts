/*
 * Cloud-mode translations in ja (devices, a phone joining by QR code,
 * signing in by e-mail, sign-out, host migration and browser key move).
 * Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesJa } from "./cloud-devices.ja";
import { emailSignInJa } from "./email-sign-in.ja";
import { phoneJoinJa } from "./phone-join.ja";
import { signOutJa } from "./sign-out.ja";

const translations: Record<string, string> = {
  ...cloudDevicesJa,
  ...emailSignInJa,
  ...phoneJoinJa,
  ...signOutJa,
};

export default translations;
