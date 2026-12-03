/*
 * First-run guide (`/welcome`) translations in ja. Loaded on demand with
 * the welcome route (`index.ts`), never blocking the local app's first paint.
 */
import { welcomeJa } from "./welcome.ja";

const translations: Record<string, string> = {
  ...welcomeJa,
};

export default translations;
