/*
 * What the two pages of signing in by e-mail share: asking for a link
 * (`email-sign-in.tsx`) and opening one (`sign-in-link.tsx`).
 */
import { type RefObject, useCallback, useEffect, useRef, useState } from "react";
import i18next from "i18next";
import type { LinkTrouble } from "@/lib/hub/email-sign-in";
import { cn } from "@/lib/cn";
import { errorText, primary, quiet, secondary } from "./ui";

/** The pages' buttons: at least 44px high under a finger, and a long word in another language wraps. */
const tall = "max-md:h-auto max-md:min-h-11 max-md:py-2";
export const mainButton = cn(primary, tall);
export const sideButton = cn(secondary, tall);
export const plainButton = cn(quiet, tall);

/** An e-mail address on a line of its own, as "check your e-mail" shows one: left to right whatever script it is in, its characters' direction kept to itself. */
export function AddressLine({ address, testId }: { address: string; testId?: string }) {
  return (
    <div data-testid={testId} className="rounded-sm border border-border bg-raised px-2.5 py-2 font-mono text-xs break-all text-fg">
      <bdi dir="ltr">{address}</bdi>
    </div>
  );
}

/** The headline of the step in view, which takes the focus as `step` changes: a screen reader says it, and Tab goes on from there. */
export function useStepTitle(step: string): RefObject<HTMLHeadingElement | null> {
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => title.current?.focus(), [step]);
  return title;
}

/** Nothing may be sent for a while: whole seconds left, counted down; `hold(ms)` starts it, from now. */
export function useHold(): { left: number; hold: (ms: number) => void } {
  const [untilMs, setUntilMs] = useState(0);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (untilMs <= now) return;
    const timer = setTimeout(() => setNow(Date.now()), Math.min(1000, untilMs - now));
    return () => clearTimeout(timer);
  }, [untilMs, now]);
  const hold = useCallback((ms: number) => {
    const at = Date.now();
    setNow(at);
    setUntilMs(at + ms);
  }, []);
  return { left: Math.max(0, Math.ceil((untilMs - now) / 1000)), hold };
}

/** When to try again, if the hub did not say. */
export const RATE_WAIT_MS = 60_000;

/** A refusal that leaves the person where they are, in words (the others have a page: `sign-in-link.tsx`). */
export function troubleText(trouble: LinkTrouble): string {
  const t = (key: string, vars?: Record<string, unknown>) => i18next.t(key, vars);
  switch (trouble.kind) {
    case "rate": {
      const ms = trouble.retryAfterMs ?? RATE_WAIT_MS;
      if (ms < 60_000) return t("Too many tries from this network. Try again in {{n}} s.", { n: Math.max(1, Math.ceil(ms / 1000)) });
      return t("Too many tries from this network. Try again in {{n}} min.", { n: Math.ceil(ms / 60_000) });
    }
    case "human":
      return t("Droppen asks for a human check that this page cannot show. Sign in another way.");
    case "off":
      return t("Signing in by e-mail is switched off for now. Sign in another way.");
    case "address":
      return t("Droppen did not accept that e-mail address: check it and try again");
    case "invalid":
      return t("this link does not work any more");
    case "used":
      return t("this link was used to add a browser already");
    case "unavailable":
      return t("Droppen is not answering properly right now: try again in a moment");
    case "offline":
      return t("Droppen could not be reached: check the connection and try again");
    case "other":
      return errorText(trouble.error);
  }
}
