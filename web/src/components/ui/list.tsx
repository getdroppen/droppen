import { CaretRightIcon } from "@phosphor-icons/react";
import { type ReactElement, type ReactNode, useId, useState } from "react";
import { Button } from "./button";
import { Spinner } from "./spinner";

type ListProps = {
  [key: `data-${string}`]: string;
  label: string;
  density?: "normal" | "compact";
  /** Replaces the entire list, so a pending request cannot also show stale rows. */
  state?: ReactElement | null;
  children?: ReactNode;
};

export function List({ label, density = "normal", state, children, ...attributes }: ListProps) {
  return (
    <div className="@container/list min-w-0">
      {state ?? (
        // A gap on the grid would reserve space even for empty tracks.
        // Each optional cell brings its own spacing instead.
        <ul
          {...attributes}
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
  [key: `data-${string}`]: string;
  title: ReactNode;
  leading?: ReactNode;
  badges?: ReactNode;
  secondary?: ReactNode;
  /** The caller can supply a local live region for changes after an action. */
  status?: ReactNode;
  meta?: ReactNode;
  toggle?: ReactNode;
  actions?: ReactNode;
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
  title, leading, badges, secondary, status, meta, toggle, actions, error, details,
  detailsLabel, defaultExpanded = false, expanded, onExpandedChange, ...attributes
}: ListRowProps) {
  const id = useId();
  const [open, setOpen] = useState(defaultExpanded);
  const shown = expanded ?? open;
  const hasStatus = present(status) || present(meta) || present(error);

  return (
    <li {...attributes} className="col-span-full grid min-w-0 grid-cols-subgrid border-border not-first:border-t">
      <div
        data-list-summary=""
        className="col-span-full grid min-h-14 min-w-0 grid-cols-subgrid items-center gap-y-1.5 px-3 py-2 hover:bg-hover group-data-[density=compact]/list:min-h-11 group-data-[density=compact]/list:py-1.5"
      >
        {present(details) && (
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
        )}
        {present(leading) && (
          <div data-list-leading="" className="col-start-2 row-start-1 mr-2 flex min-w-0 items-center wrap-anywhere [&>*]:whitespace-normal">
            {leading}
          </div>
        )}
        <div data-list-main="" className="col-start-3 row-start-1 min-w-0">
          <div className="flex items-center gap-1.5">
            <div id={id} className="truncate text-ui">{title}</div>
            {present(badges) && (
              <div className="hidden max-w-1/2 shrink-0 flex-wrap gap-1.5 wrap-anywhere @min-[44rem]/list:flex [&>*]:whitespace-normal">
                {badges}
              </div>
            )}
          </div>
          {present(secondary) && <div className="truncate font-mono text-2xs text-muted">{secondary}</div>}
        </div>
        {present(toggle) && (
          <div data-list-toggle="" className="col-start-4 row-start-1 ml-2 justify-self-end @min-[44rem]/list:col-start-5">
            {toggle}
          </div>
        )}
        {(hasStatus || present(actions)) && (
          <div className="col-span-full row-start-2 flex min-w-0 flex-wrap items-center gap-2 @min-[21rem]/list:col-start-3 @min-[44rem]/list:contents pointer-coarse:min-h-11">
            {hasStatus && (
              <div data-list-status="" className="col-start-4 row-start-1 min-w-0 wrap-anywhere text-xs tabular-nums @min-[44rem]/list:ml-2">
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
