/*
 * Voice input under way when the page went: a reload (the browser's, or the
 * desktop app's Cmd/Ctrl+R and F5), or the tab closed and opened again. The
 * recording is in this page's memory, and its transcription is one request
 * whose answer only this page would have read, so neither outlives the page:
 * there is nothing to pick up again. What can be done is to say so.
 *
 * While a recording or a transcription is under way, this tab's
 * `sessionStorage` holds a mark; it goes when the last one ends (its text
 * typed in, failed, or thrown away). A page of the tab that finds it still
 * there when voice input loads takes it, and the composer's cancel line says
 * what was lost (`cancel-notice.tsx`).
 */

/** The mark: this tab's own, not a device's (`DEVICE_KEYS` in `scripts/check-machine-keys.mjs`). */
export const INTERRUPTED_KEY = "rh.voice.interrupted";
/** A mark older than this is from a page long gone, not one just reloaded: not said. */
export const INTERRUPTED_FRESH_MS = 10 * 60_000;

type TabStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;

function tabStorage(): TabStorage | null {
  try {
    const storage = globalThis.sessionStorage;
    return storage && typeof storage.getItem === "function" ? storage : null;
  } catch {
    return null;
  }
}

/** Recordings and transcriptions under way on this page. */
let underWay = 0;

/** A recording or a transcription is under way: the tab is marked until the release is called (once). */
export function holdVoiceUnderWay(storage: TabStorage | null = tabStorage(), now = Date.now()): () => void {
  underWay++;
  try {
    storage?.setItem(INTERRUPTED_KEY, JSON.stringify({ at: now }));
  } catch {
    // storage unavailable: a reload then goes unsaid
  }
  let released = false;
  return () => {
    if (released) return;
    released = true;
    if (--underWay > 0) return;
    try {
      storage?.removeItem(INTERRUPTED_KEY);
    } catch {
      // as above
    }
  };
}

/** Whether a page of this tab before this one went with voice input under way, lately; the mark is taken either way. */
export function takeInterruptedVoice(storage: TabStorage | null = tabStorage(), now = Date.now()): boolean {
  let raw: string | null;
  try {
    raw = storage?.getItem(INTERRUPTED_KEY) ?? null;
    if (raw !== null) storage?.removeItem(INTERRUPTED_KEY);
  } catch {
    return false;
  }
  if (!raw) return false;
  try {
    const at = (JSON.parse(raw) as { at?: unknown }).at;
    return typeof at === "number" && now >= at && now - at < INTERRUPTED_FRESH_MS;
  } catch {
    return false;
  }
}
