/**
 * The app's own yes/no question and one-line prompt, as promises: what
 * `window.confirm` and `window.prompt` were for.
 *
 * Not the browser's. The macOS app's WKWebView implements neither and answers
 * both at once with "no", showing nothing, so a press behind one simply did
 * nothing there; and they look like nothing else in the app. Questions queue:
 * a second one waits for the first to be answered. `<ConfirmHost />` draws
 * them, mounted once per page (by the plugin registry, whose plugins ask
 * through it too: `host.ui.confirm`). With no host on the page — a test
 * drawing one view alone — the browser's own is asked instead.
 */
import { useEffect, useId, useRef, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { cn } from "@/lib/cn";
import { isImeKeydown } from "@/lib/ime";

export interface ConfirmOptions {
  title?: string;
  /** Destructive: the confirm button is drawn as a danger button. */
  danger?: boolean;
  confirmLabel?: string;
  cancelLabel?: string;
}

export interface PromptOptions extends ConfirmOptions {
  /** What the field starts with, selected. */
  value?: string;
}

type Question = { id: number; message: string } & (
  | (ConfirmOptions & { kind: "confirm"; answer: (yes: boolean) => void })
  | (PromptOptions & { kind: "prompt"; answer: (value: string | null) => void })
);

let asked = 0;
let queue: Question[] = [];
const listeners = new Set<() => void>();
const changed = () => {
  for (const listener of [...listeners]) listener();
};

/** Ask; resolves `true` for yes. */
export function requestConfirm(message: string, options: ConfirmOptions = {}): Promise<boolean> {
  if (listeners.size === 0) return Promise.resolve(window.confirm(message));
  return new Promise((answer) => {
    queue = [...queue, { ...options, id: ++asked, kind: "confirm", message, answer }];
    changed();
  });
}

/** Ask for one line of text; resolves it trimmed (never empty), or `null` when cancelled. */
export function requestPrompt(message: string, options: PromptOptions = {}): Promise<string | null> {
  if (listeners.size === 0) return Promise.resolve(window.prompt(message, options.value)?.trim() || null);
  return new Promise((answer) => {
    queue = [...queue, { ...options, id: ++asked, kind: "prompt", message, answer }];
    changed();
  });
}

/**
 * Answer `question` — only while it is still the one asked: a second press
 * of its button, or the dialog's own close on the way out, must not answer
 * the question waiting behind it.
 */
function settle(question: Question, value: string | boolean | null) {
  if (queue[0] !== question) return;
  queue = queue.slice(1);
  changed();
  if (question.kind === "confirm") question.answer(value === true);
  else question.answer(typeof value === "string" ? value : null);
}

const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => listeners.delete(listener);
};

/** Mounted once, by the plugin registry. */
export function ConfirmHost() {
  const current = useSyncExternalStore(subscribe, () => queue[0] ?? null);
  return (
    <Dialog
      open={current !== null}
      onOpenChange={(open, details) => {
        if (open || !current) return;
        // The input method's Esc closes its candidates, not the question.
        if (details.reason === "escape-key" && isImeKeydown(details.event)) {
          details.cancel();
          return;
        }
        settle(current, null);
      }}
    >
      {current && <Asked key={current.id} question={current} />}
    </Dialog>
  );
}

function Asked({ question }: { question: Question }) {
  const { t } = useTranslation();
  const fieldId = useId();
  const field = useRef<HTMLInputElement>(null);
  const confirmButton = useRef<HTMLButtonElement>(null);
  const [value, setValue] = useState(question.kind === "prompt" ? (question.value ?? "") : "");
  const empty = question.kind === "prompt" && value.trim() === "";
  // The starting value selected, so typing replaces it, once the dialog has put the focus in the field.
  useEffect(() => {
    if (question.kind !== "prompt") return;
    const frame = requestAnimationFrame(() => field.current?.select());
    return () => cancelAnimationFrame(frame);
  }, [question]);
  return (
    <DialogContent
      title={question.title ?? t("please confirm")}
      closeLabel={t("cancel")}
      initialFocus={question.kind === "prompt" ? field : confirmButton}
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (!empty) settle(question, question.kind === "prompt" ? value.trim() : true);
        }}
      >
        {question.kind === "prompt" ? (
          <>
            <label htmlFor={fieldId} className="block text-xs break-words whitespace-pre-wrap text-fg">
              {question.message}
            </label>
            <input
              id={fieldId}
              ref={field}
              value={value}
              onChange={(e) => setValue(e.target.value)}
              onKeyDown={(e) => {
                // Not an answer: the Enter that confirms an input method's
                // candidate, or a held one's repeats.
                if (e.key === "Enter" && (e.repeat || isImeKeydown(e))) e.preventDefault();
              }}
              autoComplete="off"
              spellCheck={false}
              className="mt-2 h-6.5 w-full border border-border bg-bg px-2 text-xs text-fg placeholder:text-faint focus:border-fg focus:outline-none pointer-coarse:h-10"
            />
          </>
        ) : (
          <p className="text-xs break-words whitespace-pre-wrap text-fg">{question.message}</p>
        )}
        <div className="flex justify-end gap-2 pt-3">
          <button
            type="button"
            onClick={() => settle(question, null)}
            className="flex h-7 items-center px-3 font-mono text-2xs text-muted hover:bg-hover hover:text-fg pointer-coarse:h-11"
          >
            {question.cancelLabel ?? t("cancel")}
          </button>
          <button
            type="submit"
            ref={confirmButton}
            disabled={empty}
            // A held Enter repeats: the first is the press, the rest are not.
            onKeyDown={(e) => {
              if (e.key === "Enter" && e.repeat) e.preventDefault();
            }}
            data-variant={question.danger ? "danger" : "primary"}
            data-signal={question.danger ? "danger" : undefined}
            className={cn(
              "flex h-7 items-center px-3 text-xs font-medium disabled:opacity-40 pointer-coarse:h-11",
              question.danger ? "border border-danger/55 text-danger hover:bg-hover" : "bg-fg text-bg hover:bg-fg/85",
            )}
          >
            {question.confirmLabel ?? t("confirm")}
          </button>
        </div>
      </form>
    </DialogContent>
  );
}
