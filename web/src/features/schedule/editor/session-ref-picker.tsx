/*
 * One of the device's sessions, by title: whom a task reports to, or tells of
 * failures. Searched, since a device has hundreds of them.
 */
import { Combobox } from "@base-ui/react/combobox";
import { CaretDownIcon, CheckIcon } from "@phosphor-icons/react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useFeedSessions } from "@/app/global-feed";
import { SourceIcon } from "@/components/source-icon";
import { shortSessionRef } from "@/features/sessions/cross-session";
import { basename } from "@/lib/format";
import { cn } from "@/lib/cn";
import type { SessionSource } from "@/features/sessions/new-session-flow";

interface SessionOption {
  /** `<source>/<id>`, or `""` for none. */
  value: string;
  label: string;
  source?: SessionSource;
  acpAgent?: string | null;
  dir?: string;
}

/** More matches than this are found by typing, not by scrolling. */
const SHOWN = 50;

export function SessionRefPicker({
  value,
  onChange,
  none,
  label,
}: {
  /** The session's ref, `""` for none, or for none yet. */
  value: string;
  onChange: (ref: string) => void;
  /** What none is called here; without it, one has to be picked. */
  none?: string;
  label: string;
}) {
  const { t } = useTranslation();
  const sessions = useFeedSessions();
  const options = useMemo<SessionOption[]>(
    () => [
      ...(none === undefined ? [] : [{ value: "", label: none }]),
      // One made outside Droppen, only read here, takes no message.
      ...(sessions ?? []).filter((session) => session.scope !== "external").map((session) => ({
        value: `${session.source}/${session.id}`,
        label: session.title?.trim() || shortSessionRef(`${session.source}/${session.id}`),
        source: session.source,
        acpAgent: session.acpAgent,
        dir: session.cwd ? basename(session.cwd) : undefined,
      })),
    ],
    [sessions, none],
  );
  const known = options.find((option) => option.value === value);
  // Archived, or deleted: the list has neither, and cannot say which.
  const missing = !known && value !== "" && sessions !== null;
  const selected: SessionOption = known ?? { value, label: value ? shortSessionRef(value) : t("pick a session") };
  return (
    <div className="flex w-full min-w-0 flex-col gap-1">
      <Combobox.Root
        items={options}
        value={selected}
        onValueChange={(next) => next && onChange(next.value)}
        isItemEqualToValue={(a, b) => a.value === b.value}
        limit={SHOWN}
      >
        <Combobox.Trigger
          aria-label={label}
          data-session-ref={value}
          className="group flex h-8 w-full min-w-0 cursor-pointer items-center justify-between gap-2 rounded-sm border border-border-field bg-bg px-3 text-left text-[13px] text-fg transition-colors hover:border-border-strong focus:border-fg data-[popup-open]:border-fg max-md:h-11 max-md:text-base"
        >
          <span className="flex min-w-0 items-center gap-1.5">
            {selected.source && <SourceIcon source={selected.source} acpAgent={selected.acpAgent} className="size-3.5 shrink-0 text-muted" />}
            <span className={cn("min-w-0 truncate", !value && "text-muted")}>{selected.label}</span>
          </span>
          <CaretDownIcon aria-hidden="true" className="size-3.5 shrink-0 text-faint transition-transform duration-150 ease-out group-data-[popup-open]:rotate-180" />
        </Combobox.Trigger>
        <Combobox.Portal>
          <Combobox.Positioner align="end" sideOffset={4} collisionPadding={8} className="z-50 outline-none">
            <Combobox.Popup
              aria-label={label}
              className="popup-motion flex max-h-[min(var(--available-height),22rem)] w-[min(24rem,var(--available-width))] min-w-[var(--anchor-width)] flex-col rounded-md border border-border-pop bg-pop shadow-popover outline-none"
            >
              <Combobox.Input
                placeholder={t("search sessions")}
                className="h-9 w-full shrink-0 rounded-t-md border-b border-border bg-transparent px-3 text-[13px] text-fg outline-none placeholder:text-faint max-md:h-11 max-md:text-base"
              />
              <Combobox.Empty className="px-3 py-2 text-[13px] text-muted empty:hidden">{t("no session matches")}</Combobox.Empty>
              <Combobox.List className="min-h-0 overflow-y-auto overscroll-contain p-px empty:hidden">
                {(option: SessionOption) => (
                  <Combobox.Item
                    key={option.value}
                    value={option}
                    className="flex min-h-8 cursor-pointer items-center gap-2 rounded-sm px-[11px] py-1 text-[13px] text-fg outline-none select-none pointer-coarse:min-h-11 data-[highlighted]:bg-hover data-[selected]:bg-selected data-[selected]:font-medium"
                  >
                    {option.source ? (
                      <SourceIcon source={option.source} acpAgent={option.acpAgent} className="size-3.5 shrink-0 text-muted" />
                    ) : null}
                    <span className="min-w-0 flex-1 truncate">{option.label}</span>
                    {option.dir && <span className="max-w-[35%] shrink-0 truncate font-mono text-2xs font-normal text-faint">{option.dir}</span>}
                    <Combobox.ItemIndicator className="flex shrink-0">
                      <CheckIcon className="size-3.5" />
                    </Combobox.ItemIndicator>
                  </Combobox.Item>
                )}
              </Combobox.List>
            </Combobox.Popup>
          </Combobox.Positioner>
        </Combobox.Portal>
      </Combobox.Root>
      {missing && (
        <p data-signal="warn" className="text-xs text-warn-fg">
          {t("not in the session list; it may be archived")}
        </p>
      )}
    </div>
  );
}
