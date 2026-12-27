/**
 * The rail of a session's inputs: a 16px gutter to the left of the transcript
 * with a dot for each input, the one the reader is in drawn larger in ink, a
 * hover (or focus) card with what it says, and a click that goes there.
 *
 * Its own column beside the scroller, not a layer over it: it covers no text
 * and none of the 2px status edges at a row's left. Drawn only where it can
 * be used (`useInputRail`): a wide view, a fine pointer, at least two inputs;
 * the header's button (`input-list.tsx`) is the way in everywhere else.
 *
 * The dots are the person's (solid) or, in a session other sessions drive,
 * theirs (hollow rings). More of them than the rail has room for, and it draws
 * a window of them centred on the reader, with `▲ +N` / `▼ +N` to page it and
 * the list button at its top for all of them.
 */
import { Popover } from "@base-ui/react/popover";
import { PreviewCard } from "@base-ui/react/preview-card";
import { CaretDownIcon, CaretUpIcon, CircleNotchIcon, ListBulletsIcon } from "@phosphor-icons/react";
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";
import { formatInt, formatTime } from "@/lib/format";
import { capCount, ordinalOf, positionAt, railLayout, RAIL_CAP, type InputList, type SessionInput } from "./input-index";
import { attachmentsText, focusCurrentRow, InputListBody, LIST_POPUP, senderOf } from "./input-list";
import type { InputRailView } from "./use-input-rail";

export { InputListButton } from "./input-list";
export { useInputRail } from "./use-input-rail";

/** The cards' surface (`peer-message.tsx`'s). */
const CARD_POPUP = "popup-motion w-72 max-w-[calc(100vw-2rem)] rounded-md border border-border-pop bg-pop p-3 shadow-popover outline-none";

/**
 * The gutter, when the rail is to be drawn. `flush`: nothing is to its left to
 * reach over (a pane of its own), so a wide count starts at its left edge.
 */
export function InputRail({ rail, flush = false }: { rail: InputRailView; flush?: boolean }) {
  if (!rail.railShown || !rail.list) return null;
  return <Rail rail={rail} list={rail.list} flush={flush} />;
}

function Rail({ rail, list, flush }: { rail: InputRailView; list: InputList; flush: boolean }) {
  const { t } = useTranslation();
  const dotsRef = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(0);
  useLayoutEffect(() => {
    const el = dotsRef.current;
    if (!el) return;
    const measure = () => setHeight(el.clientHeight);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const count = list.inputs.length;
  const reader = rail.current >= 0 ? rail.current : count - 1;
  // Where ▲/▼ moved the rail to, as an item index, so earlier inputs loading in
  // ahead of it do not move it. The reader scrolling brings it back to them.
  const [paged, setPaged] = useState<number | null>(null);
  useEffect(() => setPaged(null), [rail.current, list.origin]);
  const focus = paged === null ? reader : Math.max(0, positionAt(list.inputs, paged));
  const unloaded = list.total - count;
  const layout = railLayout(count, height, focus, unloaded);
  const shown = layout.end - layout.start;
  const pageTo = (position: number) => setPaged(list.inputs[Math.max(0, Math.min(count - 1, position))]?.index ?? null);

  // One stop for the keyboard: the dot last moved to, else the reader's.
  const [active, setActive] = useState<number | null>(null);
  const tabStop = Math.max(layout.start, Math.min(layout.end - 1, active ?? focus));
  const buttons = useRef(new Map<number, HTMLButtonElement>());
  const wantFocus = useRef<number | null>(null);
  useEffect(() => {
    if (wantFocus.current === null) return;
    buttons.current.get(wantFocus.current)?.focus();
    wantFocus.current = null;
  });
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
    if (step === 0 || count === 0) return;
    event.preventDefault();
    const next = Math.max(0, Math.min(count - 1, tabStop + step));
    setActive(next);
    if (next < layout.start || next >= layout.end) pageTo(next);
    wantFocus.current = next;
  };

  const handle = useMemo(() => PreviewCard.createHandle<number>(), []);
  const peer = list.origin === "peer";
  const dots: React.ReactNode[] = [];
  for (let at = layout.start; at < layout.end; at++) {
    const input = list.inputs[at]!;
    const isCurrent = at === rail.current;
    const jumping = rail.jumping === input.index;
    const failed = rail.failed === input.index;
    const label = t("input {{n}} of {{total}}: {{text}}", {
      n: ordinalOf(list, at),
      total: list.total,
      text: firstLine(input) || attachmentsText(input, t),
    });
    dots.push(
      <PreviewCard.Trigger
        key={input.index}
        handle={handle}
        payload={at}
        delay={150}
        closeDelay={100}
        render={<button type="button" />}
        ref={(el: HTMLElement | null) => {
          if (el) buttons.current.set(at, el as HTMLButtonElement);
          else buttons.current.delete(at);
        }}
        tabIndex={at === tabStop ? 0 : -1}
        aria-label={jumping ? t("going to this input…") : label}
        aria-current={isCurrent ? "true" : undefined}
        aria-disabled={!rail.ready || undefined}
        data-input-dot={input.index}
        {...(failed ? { "data-signal": "failed" } : {})}
        onFocus={() => setActive(at)}
        onClick={(event: React.MouseEvent) => {
          event.preventDefault();
          if (jumping) rail.cancel();
          else rail.jump(input);
        }}
        className={cn("group flex w-4 shrink-0 items-center justify-center outline-none", !rail.ready && "cursor-default")}
        style={{ height: layout.gap }}
      >
        {jumping ? (
          <CircleNotchIcon aria-hidden="true" className="size-3 animate-spin text-muted" />
        ) : (
          <span
            aria-hidden="true"
            data-shape="dot"
            className={cn(
              "block shrink-0 rounded-full group-focus-visible:outline-2 group-focus-visible:outline-offset-1 group-focus-visible:outline-fg",
              isCurrent ? "size-2" : "size-1.5",
              failed
                ? "text-danger"
                : !rail.ready
                  ? "text-border"
                  : isCurrent
                    ? "text-fg"
                    : "text-border-strong group-hover:text-muted",
              peer ? "shadow-[inset_0_0_0_1px_currentColor]" : "bg-current",
            )}
          />
        )}
      </PreviewCard.Trigger>,
    );
  }

  return (
    <nav aria-label={t("inputs in this session")} data-input-rail={list.origin} className="flex w-4 shrink-0 flex-col items-center md:ml-3">
      <RailListButton rail={rail} list={list} />
      {/* Clipped top and bottom only: a cap's count wider than the gutter shows whole. */}
      <div ref={dotsRef} onKeyDown={onKeyDown} className="flex min-h-0 w-4 flex-1 flex-col items-center justify-center overflow-y-clip">
        {layout.above + unloaded > 0 && (
          <Cap
            up
            flush={flush}
            n={layout.above + unloaded}
            onClick={() => (layout.above > 0 ? pageTo(layout.start - shown + Math.floor(shown / 2)) : rail.loadEarlier())}
            busy={rail.loadingEarlier}
          />
        )}
        {dots}
        {layout.below > 0 && <Cap up={false} flush={flush} n={layout.below} onClick={() => pageTo(layout.end + Math.floor(shown / 2))} />}
      </div>
      <PreviewCard.Root handle={handle}>
        {({ payload }) =>
          payload === undefined || !list.inputs[payload] ? null : (
            <PreviewCard.Portal>
              <PreviewCard.Positioner side="right" align="center" sideOffset={6} className="z-50 outline-none">
                <PreviewCard.Popup data-input-card={list.inputs[payload]!.index} className={CARD_POPUP}>
                  <InputCard rail={rail} list={list} at={payload} />
                </PreviewCard.Popup>
              </PreviewCard.Positioner>
            </PreviewCard.Portal>
          )
        }
      </PreviewCard.Root>
    </nav>
  );
}

/** The first line an input says, for a label. */
function firstLine(input: Pick<SessionInput, "preview">): string {
  return input.preview.split("\n", 1)[0] ?? "";
}

/**
 * `▲ +N` / `▼ +N`: the inputs past an end of the rail, and the way to them.
 * The count is one line under the caret, centred on the gutter; wider than it
 * (`+12K`), it reaches a little past both sides, drawn over the rows' edge
 * (and the sticky background tasks) but taking no pointer from them: the cap
 * is still the gutter's 16px. On desktop the gutter sits 12px inside the
 * canvas (`md:ml-3`), so even `+999K` stays clear of the canvas's edge. Where
 * nothing is to the gutter's left — a pane of its own, or a narrow window that
 * hides the list — it starts at the gutter's left edge and reaches into the
 * rows only; 5-character counts (`+100K`–`+999K`) tighten letter-spacing in
 * that flush position so their right edge keeps at least 2px clear of user
 * message cards without shifting the transcript or changing 1–4 char counts.
 */
function Cap({ up, flush, n, onClick, busy = false }: { up: boolean; flush: boolean; n: number; onClick: () => void; busy?: boolean }) {
  const { t } = useTranslation();
  const label = up
    ? n === 1
      ? t("1 earlier input")
      : t("{{n}} earlier inputs", { n: formatInt(n) })
    : n === 1
      ? t("1 later input")
      : t("{{n}} later inputs", { n: formatInt(n) });
  const text = capCount(n);
  const tight = text.length >= 5;
  const Icon = up ? CaretUpIcon : CaretDownIcon;
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      data-input-cap={up ? "up" : "down"}
      onClick={onClick}
      style={{ minHeight: RAIL_CAP }}
      className={cn("flex w-4 shrink-0 flex-col items-center gap-0.5 py-0.5 text-faint hover:bg-hover hover:text-fg", !up && "flex-col-reverse")}
    >
      {busy ? <CircleNotchIcon aria-hidden="true" className="size-3 animate-spin" /> : <Icon aria-hidden="true" className="size-3" />}
      <span
        aria-hidden="true"
        className={cn(
          "pointer-events-none relative z-30 font-mono text-2xs leading-none whitespace-nowrap tabular-nums",
          flush ? "self-start" : "max-md:self-start",
          tight && (flush ? "tracking-[-0.11em]" : "max-md:tracking-[-0.11em]"),
        )}
      >
        {text}
      </span>
    </button>
  );
}

/** The list button at the rail's top: every input, and the switch between origins. */
function RailListButton({ rail, list }: { rail: InputRailView; list: InputList }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const label = t("list every input");
  return (
    <Popover.Root
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (next) rail.opened();
      }}
    >
      <Popover.Trigger
        title={label}
        aria-label={label}
        data-input-rail-list=""
        style={{ height: RAIL_CAP }}
        className="flex w-4 shrink-0 items-center justify-center text-faint hover:bg-hover hover:text-fg"
      >
        <ListBulletsIcon aria-hidden="true" className="size-3" />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner side="right" align="start" sideOffset={4} className="z-50 outline-none">
          <Popover.Popup aria-label={t("jump to an input")} initialFocus={focusCurrentRow} className={LIST_POPUP}>
            <InputListBody
              rail={rail}
              list={list}
              onPick={(input) => {
                setOpen(false);
                rail.jump(input);
              }}
            />
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}

/** The hover card: who sent it (another session's), its first line in bold, up to three more, its number and time. */
function InputCard({ rail, list, at }: { rail: InputRailView; list: InputList; at: number }) {
  const { t } = useTranslation();
  const input = list.inputs[at]!;
  const [head = "", ...rest] = input.preview.split("\n");
  const sender = list.origin === "peer" ? senderOf(input) : null;
  const attached = attachmentsText(input, t);
  return (
    <div className="flex min-w-0 flex-col gap-1">
      {sender && <span className="truncate font-mono text-2xs text-muted">{sender}</span>}
      <p className="truncate text-xs font-semibold text-fg">{head || attached}</p>
      {rest.length > 0 && <p className="line-clamp-3 text-xs break-words whitespace-pre-line text-muted">{rest.join("\n")}</p>}
      {head && attached && <span className="font-mono text-2xs text-faint">{attached}</span>}
      <div className="mt-1 flex items-center justify-between gap-2 font-mono text-2xs tabular-nums text-faint">
        <span>{t("{{n}} of {{total}}", { n: formatInt(ordinalOf(list, at)), total: formatInt(list.total) })}</span>
        {input.at && <span>{formatTime(input.at)}</span>}
      </div>
      {rail.failed === input.index && (
        <span data-signal="failed" className="font-mono text-2xs text-danger">
          {t("could not reach this input")}
        </span>
      )}
      {!rail.ready && <span className="font-mono text-2xs text-faint">{t("available once this session is up to date")}</span>}
      {rail.ready && rail.windowOnly && <span className="font-mono text-2xs text-faint">{t("loaded part only")}</span>}
    </div>
  );
}
