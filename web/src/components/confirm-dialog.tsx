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
 * drawing one view alone — the browser's own is asked instead. A question
 * belongs to the page that asked it, as its hosts were then: when all of
 * those have gone for good (another device's page put in its place), it is
 * answered no, never asked again there. One asked of a host still there —
 * a second host's, or a new page's in the commit that put it in place — stays.
 */
import { useEffect, useId, useRef, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { Dialog, DialogContent, DialogDescription } from "@/components/ui/dialog";
import { cn } from "@/lib/cn";
import { isImeKeydown } from "@/lib/ime";
import { holdView } from "@/lib/view-hold";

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

/** `hosts`: the hosts on the page when it was asked. */
type Question = { id: number; message: string; hosts: ReadonlySet<object> } & (
  | (ConfirmOptions & { kind: "confirm"; answer: (yes: boolean) => void })
  | (PromptOptions & { kind: "prompt"; answer: (value: string | null) => void })
);

let asked = 0;
let queue: Question[] = [];
/** The hosts on the page, each by its own token: one remounted in place (StrictMode) keeps it. */
const hosts = new Set<object>();
const listeners = new Set<() => void>();
const changed = () => {
  for (const listener of [...listeners]) listener();
};

/**
 * Put a question to the hosts on the page (`make` it with its id and the
 * hosts it is asked of). With none listening yet, a microtask later: a page
 * put in place in one commit runs its own effects — a question asked as it
 * opens — before the host drawn after it has subscribed, and the app draws
 * its host after the page. Still none then, and the browser's own dialog is
 * asked (`native`): a view drawn alone, in a test.
 */
function ask(make: (id: number, asked: ReadonlySet<object>) => Question, native: () => void) {
  const put = () => {
    queue = [...queue, make(++asked, new Set(hosts))];
    changed();
  };
  if (listeners.size > 0) put();
  else queueMicrotask(() => (listeners.size > 0 ? put() : native()));
}

/** Ask; resolves `true` for yes. */
export function requestConfirm(message: string, options: ConfirmOptions = {}): Promise<boolean> {
  return new Promise((answer) =>
    ask((id, hosts) => ({ ...options, id, hosts, kind: "confirm", message, answer }), () => answer(window.confirm(message))),
  );
}

/** Ask for one line of text; resolves it trimmed (never empty), or `null` when cancelled. */
export function requestPrompt(message: string, options: PromptOptions = {}): Promise<string | null> {
  return new Promise((answer) =>
    ask((id, hosts) => ({ ...options, id, hosts, kind: "prompt", message, answer }), () => answer(window.prompt(message, options.value)?.trim() || null)),
  );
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


/** Every question none of whose hosts is still on the page, answered no: the page that asked it is gone. */
function dropOrphans() {
  const orphaned = (question: Question) => ![...question.hosts].some((host) => hosts.has(host));
  const dropped = queue.filter(orphaned);
  if (dropped.length === 0) return;
  queue = queue.filter((question) => !orphaned(question));
  changed();
  for (const question of dropped) {
    if (question.kind === "confirm") question.answer(false);
    else question.answer(null);
  }
}

/**
 * The second press of a double click (`detail` 2 and on): never an answer.
 * The first one answers, the next question is drawn under the pointer at
 * once, and the second would answer that. A key's press is `detail` 0.
 */
const repeatClick = (event: Event | undefined) => event instanceof MouseEvent && event.detail > 1;

/** Mounted once, by the plugin registry. */
export function ConfirmHost() {
  const current = useSyncExternalStore(subscribe, () => queue[0] ?? null);
  const asking = current !== null;
  const token = useRef({});
  useEffect(() => {
    const self = token.current;
    hosts.add(self);
    return () => {
      hosts.delete(self);
      // A microtask later: StrictMode's replay has put this host back by then.
      queueMicrotask(() => {
        if (!hosts.has(self)) dropOrphans();
      });
    };
  }, []);
  // The app's chords that change the view behind the question wait for its answer.
  useEffect(() => (asking ? holdView() : undefined), [asking]);
  return (
    <Dialog
      open={asking}
      onOpenChange={(open, details) => {
        if (open || !current) return;
        // The input method's Esc closes its candidates, not the question; a
        // double click's second press on the × is not a cancel.
        if ((details.reason === "escape-key" && isImeKeydown(details.event)) || repeatClick(details.event)) {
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
        // Neither button takes a double click's second press: not submitted, not cancelled.
        onClickCapture={(e) => {
          if (repeatClick(e.nativeEvent)) e.preventDefault();
        }}
      >
        {question.kind === "prompt" ? (
          <>
            <DialogDescription
              render={<label htmlFor={fieldId} />}
              className="block text-xs break-words whitespace-pre-wrap text-fg"
            >
              {question.message}
            </DialogDescription>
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
          <DialogDescription className="text-xs break-words whitespace-pre-wrap text-fg">{question.message}</DialogDescription>
        )}
        <div className="flex justify-end gap-2 pt-3">
          <button
            type="button"
            onClick={(e) => {
              if (!e.defaultPrevented) settle(question, null);
            }}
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
