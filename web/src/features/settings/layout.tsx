/**
 * The settings page's one skeleton (docs/ui-spec.md §3/§4). Components, not
 * class strings: a section, a row and a field are the same markup with the
 * same measurements wherever they appear, so a section cannot drift from the
 * others by carrying its own copy of the grid.
 *
 * - one centered content column, 60rem (`SettingsPage`, `SETTINGS_COLUMN_MAX_WIDTH`);
 * - outside heading (13px/600 sans, sentence-case) 8px above a flat `rounded-md`
 *   1px `border` `bg-card` group box with 1px dividers between rows;
 * - from a 36rem container up, a row with a flexible left label/hint column and
 *   a 14rem right-aligned control column so every control shares the box's right
 *   edge; below 36rem, stacked with full-width controls;
 * - 44px rows, 56px when the row carries a hint;
 * - label 13/18 at 500, hint 12/18 muted, value 13/18.
 */
import type { ComponentProps, ReactNode } from "react";
import { cn } from "@/lib/cn";

/** Shared max-width for the single centered settings column (60rem / 960px at default font size). */
export const SETTINGS_COLUMN_MAX_WIDTH = "max-w-[60rem]";

/** Readable line-length cap for explanatory prose inside the wider settings column. */
export const SETTINGS_PROSE_MAX_WIDTH = "max-w-[40rem]";

/** Flat 1px-bordered `rounded-md` group surface on `card`, with no drop shadow. */
export const SETTINGS_GROUP_BOX_CLASS = "overflow-hidden rounded-md border border-border bg-card";

/** The column every section's content sits in. */
export function SettingsColumn({ className, children, ...props }: ComponentProps<"div">) {
  return (
    <div className={cn("w-full", SETTINGS_COLUMN_MAX_WIDTH, className)} {...props}>
      {children}
    </div>
  );
}

/** A settings group's outside heading: 13px/600 sans, sentence-case, 8px above its box. */
export function SettingsHeading({ className, children, ...props }: ComponentProps<"h2">) {
  return (
    <h2
      data-settings-heading=""
      className={cn("text-ui font-semibold text-fg first-letter:uppercase mb-2 px-0.5", className)}
      {...props}
    >
      {children}
    </h2>
  );
}

/**
 * Shared header for settings pages and major sub-sections (Agents & accounts,
 * ACP / Instant chat, MCP servers): 14px semibold sentence-case heading with
 * optional leading icon, monospace count, status signals, and right-aligned
 * actions, aligned flush with the 60rem settings column without a bottom rule.
 */
export function SettingsHeader({
  headingId,
  icon,
  title,
  count,
  signal,
  actions,
  pinActionOnMobile = false,
  className,
  ...props
}: Omit<ComponentProps<"header">, "title"> & {
  headingId?: string;
  icon?: ReactNode;
  title: ReactNode;
  count?: ReactNode;
  signal?: ReactNode;
  actions?: ReactNode;
  /** Keeps a single short action flush right beside the heading on narrow phones. */
  pinActionOnMobile?: boolean;
}) {
  const hasActions = Boolean(actions);
  const hasMeta = Boolean(count) || Boolean(signal);
  return (
    <header
      data-settings-header=""
      className={cn(
        hasActions && pinActionOnMobile
          ? "grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-1.5 sm:flex sm:flex-wrap sm:items-center sm:justify-between"
          : "flex flex-wrap items-center justify-between gap-x-3 gap-y-2",
        className,
      )}
      {...props}
    >
      {hasActions && pinActionOnMobile ? (
        <>
          <div className="col-start-1 row-start-1 flex min-w-0 items-center gap-2 sm:order-1">
            {icon}
            <h2
              id={headingId}
              tabIndex={headingId ? -1 : undefined}
              className="min-w-0 text-sm leading-5 font-semibold text-fg outline-offset-2 first-letter:uppercase"
            >
              {title}
            </h2>
          </div>
          {hasMeta && (
            <div className="col-span-2 row-start-2 flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1 sm:order-2 sm:mr-auto">
              {count}
              {signal}
            </div>
          )}
          <div className="col-start-2 row-start-1 flex shrink-0 flex-wrap items-center justify-end gap-2 justify-self-end sm:order-3">
            {actions}
          </div>
        </>
      ) : hasActions ? (
        <>
          <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
            <div className="flex min-w-0 items-center gap-2">
              {icon}
              <h2
                id={headingId}
                tabIndex={headingId ? -1 : undefined}
                className="min-w-0 text-sm leading-5 font-semibold text-fg outline-offset-2 first-letter:uppercase"
              >
                {title}
              </h2>
            </div>
            {count}
            {signal}
          </div>
          <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2">{actions}</div>
        </>
      ) : (
        <>
          <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
            <div className="flex min-w-0 items-center gap-2">
              {icon}
              <h2
                id={headingId}
                tabIndex={headingId ? -1 : undefined}
                className="min-w-0 text-sm leading-5 font-semibold text-fg outline-offset-2 first-letter:uppercase"
              >
                {title}
              </h2>
            </div>
            {count}
          </div>
          {signal}
        </>
      )}
    </header>
  );
}

/** A settings group: outside heading above a flat framed box with 1px row dividers. */
export function SettingsSection({
  title,
  className,
  children,
  ...props
}: Omit<ComponentProps<"section">, "title"> & { title: ReactNode }) {
  return (
    <section data-settings-group="" className={cn("flex flex-col", className)} {...props}>
      <SettingsHeading>{title}</SettingsHeading>
      <div data-settings-group-box="" className={cn(SETTINGS_GROUP_BOX_CLASS, "divide-y divide-border [&>*]:!mt-0")}>
        {children}
      </div>
    </section>
  );
}

/** The settings page's shared 13/18/500 sans label style (docs/ui-spec.md §3). */
export const SETTING_LABEL_CLASS = "text-ui font-medium text-fg";

/**
 * One preference row. Below 36rem the label sits above a full-width control;
 * from 36rem the label fills the left and the control sits in a 14rem right
 * column flush to the group box's right edge. `labelExtra` keeps status lines
 * under the label, where a reader looks after reading it.
 */
export function SettingRow({
  label,
  hint,
  labelExtra,
  tight = false,
  className,
  labelClassName,
  controlClassName,
  children,
  ...props
}: Omit<ComponentProps<"div">, "children"> & {
  label?: ReactNode;
  hint?: ReactNode;
  labelExtra?: ReactNode;
  tight?: boolean;
  labelClassName?: string;
  controlClassName?: string;
  children?: ReactNode;
}) {
  return (
    <div
      data-setting-row=""
      className={cn(
        "flex w-full flex-col items-stretch gap-2 px-3 py-3 md:px-4",
        tight ? "min-h-11" : "min-h-14",
        "@min-[36rem]/settings:grid @min-[36rem]/settings:grid-cols-[minmax(0,1fr)_14rem] @min-[36rem]/settings:items-center @min-[36rem]/settings:gap-6",
        className,
      )}
      {...props}
    >
      <div className={cn("min-w-0", labelClassName)}>
        {label && <div className={SETTING_LABEL_CLASS}>{label}</div>}
        {hint && <div className={cn("mt-0.5 text-xs leading-[18px] text-muted", SETTINGS_PROSE_MAX_WIDTH)}>{hint}</div>}
        {labelExtra}
      </div>
      {children != null && (
        <div
          data-setting-control=""
          className={cn(
            "w-full min-w-0 @min-[36rem]/settings:flex @min-[36rem]/settings:justify-end",
            controlClassName,
          )}
        >
          {children}
        </div>
      )}
    </div>
  );
}

/**
 * A field in a settings section: the label above the control. `faint` is the
 * wizard's smaller voice for a value the page, not the reader, names.
 */
export function SettingField({
  label,
  hint,
  tone = "muted",
  className,
  labelClassName,
  children,
}: {
  label: ReactNode;
  hint?: ReactNode;
  tone?: "muted" | "faint";
  className?: string;
  labelClassName?: string;
  children: ReactNode;
}) {
  return (
    <label className={cn("flex flex-col gap-1", className)}>
      <span className={cn(tone === "faint" ? "text-2xs text-faint" : "text-xs text-muted", labelClassName)}>
        {label}
        {hint && <> {hint}</>}
      </span>
      {children}
    </label>
  );
}

/** A paragraph of help inside a section, at the hint's 12/18 with a 40rem measure cap. */
export function SettingsHint({ className, children, ...props }: ComponentProps<"p">) {
  return (
    <p className={cn(SETTINGS_PROSE_MAX_WIDTH, "text-xs leading-[18px] text-muted", className)} {...props}>
      {children}
    </p>
  );
}

const NOTE_TONE = {
  danger: "text-danger",
  warn: "text-warn-fg",
  ok: "text-ok",
  faint: "text-faint",
  muted: "text-muted",
} as const;

/** A status line: the one way a section says saved, failed, or not yet. */
export function SettingsNote({
  tone = "faint",
  mono = true,
  as: Tag = "span",
  title,
  className,
  children,
}: {
  tone?: keyof typeof NOTE_TONE;
  mono?: boolean;
  as?: "span" | "p" | "div";
  title?: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <Tag
      data-signal={tone === "danger" ? "failed" : tone === "warn" ? "warn" : tone === "ok" ? "ok" : undefined}
      title={title}
      className={cn(mono && "font-mono", "text-2xs", NOTE_TONE[tone], className)}
    >
      {children}
    </Tag>
  );
}

/** A label/value table inside a framed settings group box. */
export function SettingsTable({ className, children, ...props }: ComponentProps<"table">) {
  return (
    <table className={cn("w-full border-collapse", className)} {...props}>
      <tbody className="divide-y divide-border">{children}</tbody>
    </table>
  );
}

export function SettingsTableRow({ label, children }: { label: ReactNode; children: ReactNode }) {
  return (
    <tr>
      <td className="py-2 pr-4 pl-3 align-top font-mono text-2xs whitespace-nowrap text-faint md:pl-4">{label}</td>
      <td className="py-2 pr-3 font-mono text-xs [overflow-wrap:anywhere] text-fg md:pr-4 @min-[36rem]/settings:text-right">
        {children}
      </td>
    </tr>
  );
}
