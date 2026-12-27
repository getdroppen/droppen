import { ShareNetworkIcon } from "@phosphor-icons/react";
import { cn } from "@/lib/cn";
import { primary } from "./ui";

/** Whether this browser can hand something to the system's share sheet. */
export function canShare(): boolean {
  return typeof navigator !== "undefined" && typeof navigator.share === "function";
}

/** What goes to the share sheet: a link, or a text. */
type Shared = { url: string; text?: never } | { text: string; url?: never };

/**
 * A button that opens the system's share sheet on `url` or `text`. Closed by
 * the person: nothing to say. Refused (a browser that has the function and
 * not the sheet): `onFailed`, for the page to leave it to its copy button.
 */
export function ShareButton({ title, label, testId, onFailed, className, ...what }: { title: string; label: string; testId?: string; onFailed: () => void; className?: string } & Shared) {
  const share = () => {
    void navigator.share({ title, ...what }).catch((error: unknown) => {
      if (!(error instanceof DOMException && error.name === "AbortError")) onFailed();
    });
  };
  return (
    <button type="button" data-variant="primary" data-testid={testId} className={cn(primary, className)} onClick={share}>
      <ShareNetworkIcon className="size-3.5" />
      {label}
    </button>
  );
}
