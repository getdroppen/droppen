import { Dialog as BaseDialog } from "@base-ui/react/dialog";
import { XIcon } from "@phosphor-icons/react";
import { cn } from "@/lib/cn";

export const Dialog = BaseDialog.Root;
export const DialogTrigger = BaseDialog.Trigger;
/** What the dialog says, beyond its title: read out with it (`aria-describedby`). */
export const DialogDescription = BaseDialog.Description;

export function DialogContent({
  title,
  children,
  className,
  closeLabel,
  initialFocus,
  finalFocus,
}: {
  title: string;
  children: React.ReactNode;
  className?: string;
  closeLabel?: string;
  /** Where the focus starts; by default the first control, which is the header's ×. */
  initialFocus?: React.ComponentProps<typeof BaseDialog.Popup>["initialFocus"];
  finalFocus?: React.ComponentProps<typeof BaseDialog.Popup>["finalFocus"];
}) {
  return (
    <BaseDialog.Portal>
      <BaseDialog.Backdrop className="fixed inset-0 z-40 bg-black/20 dark:bg-black/60" />
      {/* Centred in the window below the top safe-area inset (0 except in a
          home-screen app iOS opens under its status bar), with a 1rem margin. */}
      <BaseDialog.Popup
        initialFocus={initialFocus}
        finalFocus={finalFocus}
        className={cn(
          "fixed top-[calc(50%+env(safe-area-inset-top,0px)/2)] left-1/2 z-50 max-h-[calc(100dvh-2rem-env(safe-area-inset-top,0px))] w-[min(26rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded-md border border-border-pop bg-pop p-3 shadow-popover outline-none",
          className,
        )}
      >
        <div className="-mx-3 -mt-3 mb-3 flex min-h-9 items-center justify-between gap-2 border-b border-border px-3">
          <BaseDialog.Title className="min-w-0 py-1.5 text-[13px] leading-5 font-semibold break-words text-fg">
            {title}
          </BaseDialog.Title>
          <BaseDialog.Close aria-label={closeLabel ?? "close"} className="flex size-5 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg pointer-coarse:size-9 pointer-coarse:focus-visible:-outline-offset-2">
            <XIcon className="size-3.5" />
          </BaseDialog.Close>
        </div>
        {children}
      </BaseDialog.Popup>
    </BaseDialog.Portal>
  );
}
