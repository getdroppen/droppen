/*
 * Boot-required translations in ja: the local app's core UI and shared
 * feature tables under the main one (`ja.ts`), so a key the main table
 * translates keeps that translation. Cloud-only (`lang-cloud-ja.ts`) and
 * first-run guide (`lang-welcome-ja.ts`) tables load on demand (`index.ts`).
 */
import { crossDeviceJa } from "./cross-device.ja";
import { ja } from "./ja";
import { linkJa } from "./link.ja";
import { onboardingJa } from "./onboarding.ja";
import { setupJa } from "./setup.ja";
import { updatesJa } from "./updates.ja";
import { voiceJa } from "./voice.ja";

const translations: Record<string, string> = {
  ...onboardingJa,
  ...crossDeviceJa,
  ...linkJa,
  ...updatesJa,
  ...voiceJa,
  ...setupJa,
  ...ja,
};

export default translations;
