/*
 * "Send a message later": the dialog over a session in which a task is made
 * that sends it one. On a phone it fills the screen. The form itself loads
 * the first time it is opened (`message-editor.tsx`).
 */
import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { MessageDialogForm } from "@/app/lazy-views";
import { Dialog, DialogContent, DialogDescription } from "@/components/ui/dialog";
import { isImeKeydown } from "@/lib/ime";

export interface MessageTarget {
  /** `<source>/<id>` */
  ref: string;
  title: string;
}

export function MessageDialog({ session, open, onOpenChange }: { session: MessageTarget; open: boolean; onOpenChange: (open: boolean) => void }) {
  const { t } = useTranslation();
  const leave = useRef<((go: () => void) => Promise<void>) | null>(null);
  const close = () => onOpenChange(false);
  return (
    <Dialog
      open={open}
      onOpenChange={(next, details) => {
        // The input method's Esc closes its candidates, not the form.
        if (next || (details.reason === "escape-key" && isImeKeydown(details.event))) return;
        if (leave.current) void leave.current(close);
        else close();
      }}
    >
      {open && (
        <DialogContent
          title={t("send a message later")}
          closeLabel={t("close")}
          className="flex max-h-[min(44rem,calc(100dvh-2rem))] w-[min(40rem,calc(100vw-2rem))] flex-col overflow-hidden max-md:top-0 max-md:left-0 max-md:h-dvh max-md:max-h-none max-md:w-full max-md:translate-x-0 max-md:translate-y-0 max-md:rounded-none max-md:border-0 max-md:pt-[calc(0.75rem+env(safe-area-inset-top,0px))] max-md:pb-[calc(0.75rem+env(safe-area-inset-bottom,0px))]"
        >
          <DialogDescription className="mb-4 min-w-0 truncate text-xs text-muted">{t("to {{title}}", { title: session.title })}</DialogDescription>
          <MessageDialogForm target={session.ref} leaveRef={leave} onClose={close} />
        </DialogContent>
      )}
    </Dialog>
  );
}
