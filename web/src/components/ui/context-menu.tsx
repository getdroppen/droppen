import { ContextMenu as BaseContextMenu } from "@base-ui/react/context-menu";
import { useEffect, useRef } from "react";
import { cn } from "@/lib/cn";

/**
 * Opened over a row of a list, where the pointer was. The list may not be
 * there on the other side of the phone's width, so the menu closes as the
 * window crosses it.
 */
export function ContextMenu(props: BaseContextMenu.Root.Props) {
  const actions = useRef<BaseContextMenu.Root.Actions>(null);
  useEffect(() => {
    const query = window.matchMedia("(min-width: 768px)");
    const close = () => actions.current?.close();
    query.addEventListener("change", close);
    return () => query.removeEventListener("change", close);
  }, []);
  return <BaseContextMenu.Root {...props} actionsRef={actions} />;
}
export const ContextMenuTrigger = BaseContextMenu.Trigger;

export function ContextMenuContent({ children }: { children: React.ReactNode }) {
  return (
    <BaseContextMenu.Portal>
      <BaseContextMenu.Positioner className="z-50 outline-none">
        <BaseContextMenu.Popup className="popup-motion max-h-[min(var(--available-height),20rem)] min-w-44 overflow-y-auto rounded-md border border-border-pop bg-pop p-px shadow-popover outline-none">
          {children}
        </BaseContextMenu.Popup>
      </BaseContextMenu.Positioner>
    </BaseContextMenu.Portal>
  );
}

export function ContextMenuItem({
  danger = false,
  className,
  ...props
}: React.ComponentProps<typeof BaseContextMenu.Item> & { danger?: boolean }) {
  return (
    <BaseContextMenu.Item
      data-signal={danger ? "failed" : undefined}
      className={cn(
        "flex min-h-8 w-full cursor-pointer items-center gap-2 rounded-sm px-[11px] py-1 text-left text-xs outline-none pointer-coarse:min-h-11",
        "data-[highlighted]:bg-hover",
        danger ? "text-danger" : "text-fg",
        className,
      )}
      {...props}
    />
  );
}
