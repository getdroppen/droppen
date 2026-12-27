import { touchScreenMac } from "@/lib/hub/api";

/**
 * Whether this page is open on a phone or a tablet, by its User-Agent (an
 * iPad asking for desktop sites calls itself a Mac: its touch screen says
 * otherwise). It picks what a screen starts on, never what it can do: a
 * phone holds a camera and is awkward to type a long text on, any other
 * device shows and types a code more easily than it scans one.
 */
export function isPhone(): boolean {
  if (typeof navigator === "undefined") return false;
  return /Mobi|Android|iPhone|iPad/i.test(navigator.userAgent ?? "") || touchScreenMac();
}
