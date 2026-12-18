import { Dialog as BaseDialog } from "@base-ui/react/dialog";
import { XIcon } from "@phosphor-icons/react";
import { cn } from "@/lib/cn";

/**
 * A dialog that rises from the bottom edge of a phone's screen: the shared
 * dialog's surface (`pop`, a 1px `border-pop` top line, the floating layers'
 * `md` corners at the top, their elevation), as wide as the screen, at most 70% of its height, and clear of the
 * home indicator and the side insets (`pb-safe px-safe`). Its body is a
 * column that scrolls inside it, so a child that fills it (`flex-1 min-h-0`)
 * can keep its own header in sight and scroll only what is under it. Base
 * UI's dialog, so focus is trapped, Esc and a tap on the backdrop close it,
 * and focus goes back to what opened it.
 */
export function BottomSheet({
  open,
  onOpenChange,
  title,
  closeLabel,
  children,
  className,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: React.ReactNode;
  closeLabel: string;
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <BaseDialog.Root open={open} onOpenChange={onOpenChange}>
      <BaseDialog.Portal>
        <BaseDialog.Backdrop className="fixed inset-0 z-40 bg-black/20 dark:bg-black/60" />
        <BaseDialog.Popup
          data-bottom-sheet=""
          className={cn(
            "popup-motion fixed inset-x-0 bottom-0 z-50 flex max-h-[70dvh] flex-col rounded-t-md border-t border-border-pop bg-pop pb-safe px-safe shadow-popover outline-none",
            className,
          )}
        >
          <div className="flex min-h-11 shrink-0 items-center justify-between gap-2 border-b border-border px-3">
            <BaseDialog.Title className="min-w-0 py-1.5 text-sm font-semibold break-words text-fg">{title}</BaseDialog.Title>
            <BaseDialog.Close aria-label={closeLabel} className="flex size-9 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg">
              <XIcon className="size-4" />
            </BaseDialog.Close>
          </div>
          <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">{children}</div>
        </BaseDialog.Popup>
      </BaseDialog.Portal>
    </BaseDialog.Root>
  );
}
