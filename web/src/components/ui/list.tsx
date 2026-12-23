import { CaretRightIcon } from "@phosphor-icons/react";
import { type ReactElement, type ReactNode, type Ref, useId, useState } from "react";
import { cn } from "@/lib/cn";
import { Button } from "./button";
import { Spinner } from "./spinner";

type ListProps = {
  [key: `data-${string}`]: string | undefined;
  label: string;
  density?: "normal" | "compact" | "relaxed";
  /** Optional ref to the underlying `<ul>` (e.g. for drag-and-drop sorting). */
  listRef?: Ref<HTMLUListElement>;
  /** Replaces the entire list, so a pending request cannot also show stale rows. */
  state?: ReactElement | null;
  children?: ReactNode;
};

export function List({ label, density = "normal", listRef, state, children, ...attributes }: ListProps) {
  return (
    <div className="@container/list min-w-0">
      {state ?? (
        // A gap on the grid would reserve space even for empty tracks.
        // Each optional cell brings its own spacing instead.
        <ul
          {...attributes}
          ref={listRef}
          aria-label={label}
          data-density={density}
          className="group/list grid grid-cols-[auto_fit-content(22%)_minmax(0,1fr)_auto] @min-[44rem]/list:grid-cols-[auto_fit-content(16%)_minmax(0,1fr)_fit-content(26%)_auto_fit-content(34%)]"
        >
          {children}
        </ul>
      )}
    </div>
  );
}

type ListRowProps = {
  [key: `data-${string}`]: string | undefined;
  className?: string;
  /**
   * Below 44rem, `stacked-mobile` keeps leading + actions on row 1 and moves
   * rich multi-line main content and status to rows 2–3, while desktop >= 44rem
   * uses the same shared 6-track subgrid.
   */
  layout?: "default" | "stacked-mobile";
  /** Optional column-1 prefix control when `details` is not used (e.g. a drag handle). */
  prepend?: ReactNode;
  /** Optional full body rendered inside the main cell instead of truncated title/secondary. */
  main?: ReactNode;
  /** Optional inline panel below the summary row with a 1px top divider (no nested box). */
  panel?: ReactNode;
  /** Aligns `panel` either across the full row (`full`) or starting at the main column track (`main`). */
  panelAlign?: "full" | "main";
  /** Optional overlay children inside the `<li>` (e.g. drag drop indicators). */
  overlay?: ReactNode;
  /** Hides only the `status` slot below 44rem while keeping `error` and `meta` visible. */
  hideStatusOnMobile?: boolean;
  title?: ReactNode;
  leading?: ReactNode;
  badges?: ReactNode;
  secondary?: ReactNode;
  /** The caller can supply a local live region for changes after an action. */
  status?: ReactNode;
  meta?: ReactNode;
  toggle?: ReactNode;
  actions?: ReactNode;
  /** Below 44rem, keeps `actions` on the first line: for a row with neither a toggle nor a status, whose second line would hold them alone. */
  pinActions?: boolean;
  error?: ReactNode;
  details?: ReactNode;
  detailsLabel?: string;
  defaultExpanded?: boolean;
  expanded?: boolean;
  onExpandedChange?: (expanded: boolean) => void;
};

function present(node: ReactNode): boolean {
  if (Array.isArray(node)) return node.some(present);
  return node != null && typeof node !== "boolean" && node !== "";
}

export function ListRow({
  className, layout = "default", prepend, main, panel, panelAlign = "full", overlay, hideStatusOnMobile = false,
  title, leading, badges, secondary, status, meta, toggle, actions, pinActions = false, error, details,
  detailsLabel, defaultExpanded = false, expanded, onExpandedChange, ...attributes
}: ListRowProps) {
  const id = useId();
  const [open, setOpen] = useState(defaultExpanded);
  const shown = expanded ?? open;
  const hasStatus = present(status) || present(meta) || present(error);
  const stackedMobile = layout === "stacked-mobile";
  const hasCustomMain = present(main);

  return (
    <li
      {...attributes}
      className={cn(
        "col-span-full grid min-w-0 grid-cols-subgrid border-border not-first:border-t",
        className,
      )}
    >
      {overlay}
      <div
        data-list-summary=""
        className="col-span-full grid min-h-14 min-w-0 grid-cols-subgrid items-center gap-y-1.5 px-3 py-2 hover:bg-hover group-data-[density=compact]/list:min-h-11 group-data-[density=compact]/list:py-1.5 group-data-[density=relaxed]/list:py-3"
      >
        {present(details) ? (
          <Button
            variant="ghost"
            className="col-start-1 row-start-1 mr-1.5 w-7 px-0 pointer-coarse:size-9"
            aria-label={detailsLabel}
            aria-labelledby={detailsLabel ? undefined : id}
            aria-expanded={shown}
            aria-controls={`${id}-details`}
            onClick={() => {
              if (expanded === undefined) setOpen(!shown);
              onExpandedChange?.(!shown);
            }}
          >
            <CaretRightIcon aria-hidden="true" className={shown ? "rotate-90" : undefined} />
          </Button>
        ) : present(prepend) ? (
          <div data-list-prepend="" className="col-start-1 row-start-1 mr-3 flex items-center">
            {prepend}
          </div>
        ) : null}
        {present(leading) && (
          <div
            data-list-leading=""
            className={cn(
              "col-start-2 row-start-1 mr-2 flex min-w-0 items-center wrap-anywhere [&>*]:whitespace-normal",
              stackedMobile && "col-span-2 @min-[44rem]/list:col-span-1 @min-[44rem]/list:min-w-max",
            )}
          >
            {leading}
          </div>
        )}
        <div
          id={hasCustomMain ? id : undefined}
          data-list-main=""
          className={cn(
            "min-w-0",
            stackedMobile
              ? "col-start-2 col-span-3 row-start-2 @min-[44rem]/list:col-start-3 @min-[44rem]/list:col-span-1 @min-[44rem]/list:row-start-1"
              : "col-start-3 row-start-1",
          )}
        >
          {hasCustomMain ? (
            main
          ) : (
            <>
              <div className="flex items-center gap-1.5">
                <div id={id} className="truncate text-ui">{title}</div>
                {present(badges) && (
                  <div className="hidden max-w-1/2 shrink-0 flex-wrap gap-1.5 wrap-anywhere @min-[44rem]/list:flex [&>*]:whitespace-normal">
                    {badges}
                  </div>
                )}
              </div>
              {present(secondary) && <div className="truncate font-mono text-2xs text-muted">{secondary}</div>}
            </>
          )}
        </div>
        {present(toggle) && (
          <div data-list-toggle="" className="col-start-4 row-start-1 ml-2 justify-self-end @min-[44rem]/list:col-start-5">
            {toggle}
          </div>
        )}
        {stackedMobile ? (
          <>
            {hasStatus && (
              <div
                data-list-status=""
                className={cn(
                  "col-start-2 col-span-3 row-start-3 min-w-0 wrap-anywhere text-xs tabular-nums @min-[44rem]/list:col-start-4 @min-[44rem]/list:col-span-1 @min-[44rem]/list:row-start-1 @min-[44rem]/list:ml-2",
                  hideStatusOnMobile && !present(error) && !present(meta) && "hidden @min-[44rem]/list:block",
                )}
              >
                {present(status) && (
                  <div className={hideStatusOnMobile ? "hidden @min-[44rem]/list:block" : undefined}>
                    {status}
                  </div>
                )}
                {present(error) && <div data-signal="failed" className="text-danger">{error}</div>}
                {present(meta) && <div className="font-mono text-2xs text-muted">{meta}</div>}
              </div>
            )}
            {present(actions) && (
              <div
                data-list-actions=""
                className="col-start-4 row-start-1 ml-2 flex min-w-0 flex-wrap items-center justify-end gap-1.5 justify-self-end @min-[44rem]/list:col-start-6 @min-[44rem]/list:justify-self-stretch"
              >
                {actions}
              </div>
            )}
          </>
        ) : pinActions && !hasStatus && !present(toggle) ? (
          present(actions) && (
            <div
              data-list-actions=""
              className="col-start-4 row-start-1 ml-2 flex items-center justify-end gap-1.5 self-start @min-[44rem]/list:col-start-6 @min-[44rem]/list:self-center"
            >
              {actions}
            </div>
          )
        ) : (hasStatus || present(actions)) && (
          <div className="col-span-full row-start-2 flex min-w-0 flex-wrap items-center gap-2 @min-[21rem]/list:col-start-3 @min-[44rem]/list:contents pointer-coarse:min-h-11">
            {hasStatus && (
              <div
                data-list-status=""
                className="col-start-4 row-start-1 min-w-0 wrap-anywhere text-xs tabular-nums @min-[44rem]/list:ml-2"
              >
                {present(status) && <div>{status}</div>}
                {present(error) && <div data-signal="failed" className="text-danger">{error}</div>}
                {present(meta) && <div className="font-mono text-2xs text-muted">{meta}</div>}
              </div>
            )}
            {present(actions) && (
              <div
                data-list-actions=""
                className="col-start-6 row-start-1 ml-auto flex min-w-0 flex-wrap items-center justify-end gap-1.5 @min-[44rem]/list:ml-2"
              >
                {actions}
              </div>
            )}
          </div>
        )}
      </div>
      {present(panel) && (
        <div
          data-list-panel=""
          className={cn(
            "col-span-full min-w-0 border-t border-border px-3 py-2.5",
            panelAlign === "main" && "grid grid-cols-subgrid",
          )}
        >
          {panelAlign === "main" ? (
            <div className="col-start-2 col-span-3 min-w-0 @min-[44rem]/list:col-start-3 @min-[44rem]/list:col-span-4">
              {panel}
            </div>
          ) : (
            panel
          )}
        </div>
      )}
      {present(details) && (
        <div
          id={`${id}-details`}
          hidden={!shown}
          data-list-details=""
          className="col-span-full min-w-0 border-t border-border px-3 py-2 wrap-anywhere text-xs select-text"
        >
          {details}
        </div>
      )}
    </li>
  );
}

type ListStateProps = {
  kind: "empty" | "loading" | "error";
  children: ReactNode;
  action?: ReactNode;
};

export function ListState({ kind, children, action }: ListStateProps) {
  const loading = kind === "loading";
  const failed = kind === "error";
  return (
    <div
      data-list-state={kind}
      aria-busy={loading || undefined}
      className="flex min-h-14 flex-wrap items-center gap-2 px-3 py-2 wrap-anywhere text-xs text-muted"
    >
      {loading && <Spinner className="p-0" />}
      <div role={failed ? "alert" : "status"} data-signal={failed ? "failed" : undefined} className={failed ? "text-danger" : undefined}>
        {children}
      </div>
      {action}
    </div>
  );
}
