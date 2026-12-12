/*
 * Boot-required translations in zh-TW: the local app's core UI and shared
 * feature tables under the main one (`zh-TW.ts`), so a key the main table
 * translates keeps that translation. Cloud-only (`lang-cloud-zh-TW.ts`) and
 * first-run guide (`lang-welcome-zh-TW.ts`) tables load on demand (`index.ts`).
 */
import { crossDeviceZhTW } from "./cross-device.zh-TW";
import { linkZhTW } from "./link.zh-TW";
import { onboardingZhTW } from "./onboarding.zh-TW";
import { setupZhTW } from "./setup.zh-TW";
import { updatesZhTW } from "./updates.zh-TW";
import { voiceZhTW } from "./voice.zh-TW";
import { zhTW } from "./zh-TW";

const translations: Record<string, string> = {
  ...onboardingZhTW,
  ...crossDeviceZhTW,
  ...linkZhTW,
  ...updatesZhTW,
  ...voiceZhTW,
  ...setupZhTW,
  ...zhTW,
};

export default translations;
