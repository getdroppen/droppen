/*
 * First-run guide (`/welcome`) translations in zh-TW. Loaded on demand with
 * the welcome route (`index.ts`), never blocking the local app's first paint.
 */
import { welcomeZhTW } from "./welcome.zh-TW";

const translations: Record<string, string> = {
  ...welcomeZhTW,
};

export default translations;
