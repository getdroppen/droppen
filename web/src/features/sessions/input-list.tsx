/**
 * The list of a session's inputs: every one of the origin shown, newest at the
 * bottom, the one the reader is in marked and brought into sight. One list
 * for three doors — the rail's list button and the header's button on a wide
 * screen (a popover), and the header's button on a touch screen (a bottom
 * sheet). Picking a row closes it and jumps there; nothing here asks the
 * server for anything but earlier inputs, and only when the reader presses
 * for them.
 */
import { Popover } from "@base-ui/react/popover";
import { CircleNotchIcon, ListBulletsIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { BottomSheet } from "@/components/ui/bottom-sheet";
import { cn } from "@/lib/cn";
import { formatInt, formatTime } from "@/lib/format";
import { ordinalOf, type InputList, type InputOrigin, type SessionInput } from "./input-index";
import type { InputRailView } from "./use-input-rail";

/**
 * The header's icon buttons (the search's beside it is the same): 36px under a
 * finger, as the back button, and side by side there (`-mx-1` takes back the
 * row's 8px gap), so the title keeps its room beside a long status. With no
 * gap left, the keyboard ring is drawn inside each button.
 */
const ICON_BUTTON =
  "flex size-6 shrink-0 items-center justify-center rounded text-muted hover:bg-hover hover:text-fg disabled:pointer-events-none disabled:opacity-40 pointer-coarse:-mx-1 pointer-coarse:size-9 pointer-coarse:focus-visible:-outline-offset-2";

/** The popover's surface: the menus' and the cards' (`pop`, 1px `border-pop`, `md` corners, 1px in, the popover elevation). */
export const LIST_POPUP =
  "popup-motion flex max-h-[min(28rem,70dvh)] w-80 max-w-[calc(100vw-2rem)] flex-col rounded-md border border-border-pop bg-pop p-px shadow-popover outline-none";

/**
 * A popover's focus as it opens: the row of the input the reader is in. Its
 * default, the first row, would scroll the list back to its top.
 */
export const focusCurrentRow = (): HTMLElement | true =>
  document.querySelector<HTMLElement>("[data-input-row][aria-current]") ?? true;

type Translate = (key: string, values?: Record<string, string | number>) => string;

/** What an input that says nothing came with: its attachments. */
export function attachmentsText(input: Pick<SessionInput, "images" | "files">, t: Translate): string {
  const parts: string[] = [];
  if (input.images > 0) parts.push(t("images: {{n}}", { n: input.images }));
  if (input.files > 0) parts.push(t("files: {{n}}", { n: input.files }));
  return parts.join(" · ");
}

/** Who sent another session's message, as its envelope names them. */
export function senderOf(input: Pick<SessionInput, "fromName" | "fromRef">): string | null {
  return input.fromName ?? input.fromRef ?? null;
}

/** The two origins, for a session that has enough of both. */
function OriginSwitch({ rail }: { rail: InputRailView }) {
  const { t } = useTranslation();
  const option = (origin: InputOrigin, label: string, n: number) => (
    <button
      type="button"
      aria-pressed={rail.origin === origin}
      data-input-origin={origin}
      onClick={() => rail.setOrigin(origin)}
      className={cn(
        "flex h-full min-w-0 flex-1 items-center justify-center gap-1.5 px-2 text-xs",
        rail.origin === origin ? "bg-fg text-bg" : "text-muted hover:bg-hover hover:text-fg",
      )}
    >
      <span className="truncate">{label}</span>
      <span className="shrink-0 font-mono text-2xs tabular-nums">{formatInt(n)}</span>
    </button>
  );
  return (
    <div role="group" aria-label={t("inputs in this session")} className="flex h-8 min-w-0 flex-1 divide-x divide-border overflow-hidden rounded-sm border border-border-strong max-md:h-9">
      {option("person", t("my inputs"), rail.counts.person)}
      {option("peer", t("from other sessions"), rail.counts.peer)}
    </div>
  );
}

/** The list itself, for a popover or a sheet. */
export function InputListBody({ rail, list, onPick }: { rail: InputRailView; list: InputList; onPick: (input: SessionInput) => void }) {
  const { t } = useTranslation();
  const listRef = useRef<HTMLUListElement>(null);
  // The input the reader is in, in sight as the list opens.
  useEffect(() => {
    const row = listRef.current?.querySelector<HTMLElement>("[aria-current]");
    if (row && typeof row.scrollIntoView === "function") row.scrollIntoView({ block: "center" });
  }, []);
  return (
    <div data-input-list={list.origin} className="flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 items-center gap-2 border-b border-border px-3 py-1.5">
        {rail.switchable ? (
          <OriginSwitch rail={rail} />
        ) : (
          <span data-label="" className="label-caps min-w-0 flex-1 truncate text-2xs text-muted">{list.origin === "peer" ? t("from other sessions") : t("my inputs")}</span>
        )}
        {!rail.switchable && <span className="shrink-0 font-mono text-2xs tabular-nums text-faint">{formatInt(list.total)}</span>}
      </div>
      {rail.windowOnly && (
        <div data-input-window-only="" className="shrink-0 border-b border-border px-3 py-1 font-mono text-2xs text-faint">
          {t("loaded part only")}
        </div>
      )}
      <ul ref={listRef} className="min-h-0 flex-1 overflow-y-auto">
        {list.truncated && (
          <li>
            <button
              type="button"
              onClick={rail.loadEarlier}
              disabled={rail.loadingEarlier || !rail.ready}
              className="flex h-8 w-full items-center justify-center gap-1.5 border-b border-border font-mono text-2xs text-faint hover:bg-hover hover:text-muted focus-visible:-outline-offset-2 disabled:pointer-events-none max-md:h-11"
            >
              {rail.loadingEarlier && <CircleNotchIcon className="size-3 animate-spin" />}
              {t("load earlier inputs")}
            </button>
          </li>
        )}
        {list.inputs.map((input, at) => {
          const currentRow = at === rail.current;
          const sender = list.origin === "peer" ? senderOf(input) : null;
          return (
            <li key={input.index}>
              <button
                type="button"
                data-input-row={input.index}
                aria-current={currentRow ? "true" : undefined}
                aria-disabled={!rail.ready || undefined}
                onClick={() => rail.ready && onPick(input)}
                className={cn(
                  "flex min-h-11 w-full items-start gap-2 rounded-sm px-3 py-1.5 text-left hover:bg-hover focus-visible:-outline-offset-2",
                  currentRow && "bg-selected",
                  !rail.ready && "cursor-default text-faint",
                )}
              >
                <span
                  aria-hidden="true"
                  data-shape="dot"
                  className={cn(
                    "mt-1.5 size-1.5 shrink-0 rounded-full",
                    currentRow ? "text-fg" : "text-border-strong",
                    list.origin === "peer" ? "shadow-[inset_0_0_0_1px_currentColor]" : "bg-current",
                  )}
                />
                <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span className="flex min-w-0 items-center gap-1.5 font-mono text-2xs tabular-nums text-faint">
                    <span className="shrink-0">#{formatInt(ordinalOf(list, at))}</span>
                    {input.at && <span className="shrink-0">{formatTime(input.at)}</span>}
                    {sender && <span className="min-w-0 truncate text-muted">{sender}</span>}
                    {rail.jumping === input.index && <CircleNotchIcon aria-hidden="true" className="ml-auto size-3 shrink-0 animate-spin" />}
                  </span>
                  <span className="line-clamp-2 text-xs break-words whitespace-pre-line text-fg">
                    {input.preview || attachmentsText(input, t)}
                  </span>
                </span>
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/**
 * The header's way to the list: beside the search button, wherever the rail
 * is not drawn — a touch screen (a bottom sheet) or a narrow view (a popover).
 * While a jump it started runs it spins; one that could not get there shows
 * for a moment in the failure colour.
 */
export function InputListButton({ rail }: { rail: InputRailView }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const list = rail.list;
  if (!rail.buttonShown || !list) return null;
  const failed = rail.failed !== null;
  const label = rail.jumping !== null ? t("going to this input…") : failed ? t("could not reach this input") : t("jump to an input");
  const change = (next: boolean) => {
    setOpen(next);
    if (next) rail.opened();
  };
  const pick = (input: SessionInput) => {
    setOpen(false);
    rail.jump(input);
  };
  const icon =
    rail.jumping !== null ? <CircleNotchIcon className="size-3.5 animate-spin" /> : <ListBulletsIcon className="size-3.5" />;
  const buttonProps = {
    title: label,
    "aria-label": label,
    "data-input-list-button": list.origin,
    ...(failed ? { "data-signal": "failed" } : {}),
    className: cn(ICON_BUTTON, failed && "text-danger"),
  };
  if (rail.sheet) {
    return (
      <>
        <button type="button" {...buttonProps} onClick={() => change(true)}>
          {icon}
        </button>
        <BottomSheet
          open={open}
          onOpenChange={change}
          title={t("jump to an input")}
          closeLabel={t("close")}
        >
          <InputListBody rail={rail} list={list} onPick={pick} />
        </BottomSheet>
      </>
    );
  }
  return (
    <Popover.Root open={open} onOpenChange={change}>
      <Popover.Trigger {...buttonProps}>{icon}</Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner side="bottom" align="end" sideOffset={4} className="z-50 outline-none">
          <Popover.Popup aria-label={t("jump to an input")} initialFocus={focusCurrentRow} className={LIST_POPUP}>
            <InputListBody rail={rail} list={list} onPick={pick} />
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}
