/*
 * Cloud-mode translations in zh-CN (devices, sign-out, host migration and
 * browser key move). Loaded on demand when a page runs in cloud mode
 * (`index.ts`), never blocking the local app's first paint.
 */
import { cloudDevicesZhCN } from "./cloud-devices.zh-CN";
import { hostsZhCN } from "./hosts.zh-CN";
import { moveZhCN } from "./move.zh-CN";
import { signOutZhCN } from "./sign-out.zh-CN";

const translations: Record<string, string> = {
  ...cloudDevicesZhCN,
  ...signOutZhCN,
  ...hostsZhCN,
  ...moveZhCN,
};

export default translations;
