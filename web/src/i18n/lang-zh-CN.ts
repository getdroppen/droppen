/*
 * Boot-required translations in zh-CN: the local app's core UI and shared
 * feature tables under the main one (`zh-CN.ts`), so a key the main table
 * translates keeps that translation. Cloud-only (`lang-cloud-zh-CN.ts`) and
 * first-run guide (`lang-welcome-zh-CN.ts`) tables load on demand (`index.ts`).
 */
import { crossDeviceZhCN } from "./cross-device.zh-CN";
import { linkZhCN } from "./link.zh-CN";
import { onboardingZhCN } from "./onboarding.zh-CN";
import { setupZhCN } from "./setup.zh-CN";
import { updatesZhCN } from "./updates.zh-CN";
import { voiceZhCN } from "./voice.zh-CN";
import { zhCN } from "./zh-CN";

const translations: Record<string, string> = {
  ...onboardingZhCN,
  ...crossDeviceZhCN,
  ...linkZhCN,
  ...updatesZhCN,
  ...voiceZhCN,
  ...setupZhCN,
  ...zhCN,
};

export default translations;
