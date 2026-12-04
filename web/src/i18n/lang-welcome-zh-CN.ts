/*
 * First-run guide (`/welcome`) translations in zh-CN. Loaded on demand with
 * the welcome route (`index.ts`), never blocking the local app's first paint.
 */
import { welcomeZhCN } from "./welcome.zh-CN";

const translations: Record<string, string> = {
  ...welcomeZhCN,
};

export default translations;
