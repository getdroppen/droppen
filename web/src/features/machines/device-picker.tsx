/*
 * Which device something is on, where the page holds more than one
 * (`docs/local-aggregator.md` §6.5): the device of a new session or of a
 * pane's content, the device whose settings are shown, and the name a pane
 * carries in its header when a screen shows more than one device.
 *
 * Everything here reads what the page already knows of each device
 * (`MachineInfo`) and dials nothing: choosing a device is what asks for it
 * (the caller holds it, `useHoldMachine`).
 */
import i18n from "i18next";
import { CheckIcon, CaretDownIcon, DesktopIcon } from "@phosphor-icons/react";
import { Popover as BasePopover } from "@base-ui/react/popover";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Popover, PopoverTrigger } from "@/components/ui/popover";
import { cn } from "@/lib/cn";
import { formatMoment } from "@/lib/format";
import { useInfoOf, useOpenMachines } from "@/lib/machines/context";
import { LOCAL, type MachineKey } from "@/lib/machines/key";
import { isOpen, runtimeFor } from "@/lib/machines/registry";
import type { MachineInfo } from "@/lib/machines/runtime";

type T = (key: string, opts?: Record<string, unknown>) => string;

/** Whether a device can be asked for something new right now (a session started, a terminal opened). */
export function canStartOn(info: MachineInfo): boolean {
  return info.state !== "offline" && info.live !== "stale" && info.live !== "refused" && info.readOnly !== true;
}

/**
 * Whether `machine` is shown here read-only (another device, through the
 * local app's gateway): nothing kept on this page — a pane, a screen —
 * should name it.
 */
export function readOnlyHere(machine: MachineKey): boolean {
  return isOpen(machine) && runtimeFor(machine).info().get().readOnly === true;
}

/** A device's name as the page says it: "this device" for the local app's own server. */
export function deviceLabel(info: MachineInfo, t: T): string {
  return info.key === LOCAL ? t("this device") : info.name;
}

/** What a device's row says besides its name: nothing while the page is live on it. */
export function deviceNote(info: MachineInfo, t: T, opts: { forStarting?: boolean; lang?: string } = {}): string | null {
  if (info.readOnly && opts.forStarting) return t("read-only here: start new sessions on that device itself");
  if (info.state === "offline") {
    if (opts.forStarting) return t("offline — a new session needs it online");
    return info.copyAsOf ? t("offline copy · as of {{time}}", { time: formatMoment(info.copyAsOf, opts.lang ?? i18n.language) }) : t("offline");
  }
  if (info.live === "stale") return t("waiting for another of your devices to confirm");
  if (info.live === "refused") return t("this device does not accept control from this browser");
  if (info.live === "live") return null;
  if (info.readOnly) return info.state === "online" ? t("read-only here") : t(info.state);
  if (info.live === "connecting") return t("connecting…");
  return t(info.state);
}

/**
 * The order a device picker offers its default in (§6.5): the device of the
 * view it was opened from, then the one used last, then the home — the first
 * of them that is on the page and, where it matters (`usable`), can start
 * something; failing all, the first device that can, else the home.
 */
export function defaultDevice(input: {
  open: readonly MachineKey[];
  here?: MachineKey | null;
  last?: MachineKey | null;
  home: MachineKey;
  usable?: (machine: MachineKey) => boolean;
}): MachineKey {
  const { open, home, usable = () => true } = input;
  for (const candidate of [input.here, input.last, home]) {
    if (candidate && open.includes(candidate) && usable(candidate)) return candidate;
  }
  return open.find(usable) ?? home;
}

/**
 * A device's state, as a round status dot (`[data-shape="dot"]`).
 * `title`: what it says on hover (`undefined`: the state's own word); `null`:
 * nothing, where the state is said beside it.
 */
export function DeviceDot({ state, title }: { state: MachineInfo["state"]; title?: string | null }) {
  const { t } = useTranslation();
  return (
    <span
      data-shape="dot"
      data-signal={state === "online" ? "online" : state === "offline" ? "offline" : undefined}
      title={title === null ? undefined : (title ?? t(state))}
      className={cn(
        "size-[7px] shrink-0 rounded-full",
        state === "online" ? "bg-ok" : state === "unknown" ? "shadow-[inset_0_0_0_1.25px_var(--color-faint)]" : "bg-danger",
      )}
    />
  );
}

/** A pane's device, in its header: its state and its name. */
export function DeviceChip({ machine }: { machine: MachineKey }) {
  const { t, i18n: tr } = useTranslation();
  const info = useInfoOf(machine);
  const note = deviceNote(info, t, { lang: tr.language });
  const name = deviceLabel(info, t);
  return (
    <span
      data-pane-device={machine}
      title={note ? `${t("on this device: {{name}}", { name })} · ${note}` : t("on this device: {{name}}", { name })}
      className="flex max-w-36 min-w-0 shrink items-center gap-1.5 rounded-sm px-1.5 font-mono text-2xs text-muted"
    >
      <DeviceDot state={info.state} />
      <span className="truncate">{name}</span>
    </span>
  );
}

function DeviceRow({
  machine,
  selected,
  forStarting,
  onSelect,
}: {
  machine: MachineKey;
  selected: boolean;
  forStarting: boolean;
  onSelect: () => void;
}) {
  const { t, i18n: tr } = useTranslation();
  const info = useInfoOf(machine);
  const note = deviceNote(info, t, { forStarting, lang: tr.language });
  const disabled = forStarting && !canStartOn(info);
  return (
    <button
      type="button"
      data-device={machine}
      aria-current={selected ? "true" : undefined}
      disabled={disabled}
      onClick={onSelect}
      className={cn(
        // Matches SelectItem (docs/ui-spec.md §2): 32px rows (44px touch),
        // rounded-sm inside p-px rounded-md popup (concentric 6 = 4 + 2).
        "flex min-h-8 w-full cursor-pointer items-center gap-2 rounded-sm px-[11px] py-1 text-left text-[13px] transition-colors pointer-coarse:min-h-11 disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent",
        selected ? "bg-selected font-medium text-fg" : "text-muted hover:bg-hover hover:text-fg",
      )}
    >
      <DeviceDot state={info.state} />
      <DesktopIcon aria-hidden="true" className="size-4 shrink-0 text-faint" />
      <span className="max-w-[60%] shrink-0 truncate text-fg" title={machine}>
        {deviceLabel(info, t)}
      </span>
      <span
        title={note ?? undefined}
        data-signal={info.state === "offline" ? "offline" : undefined}
        className={cn("min-w-0 flex-1 truncate text-right text-xs", info.state === "offline" ? "text-danger" : "text-faint")}
      >
        {note}
      </span>
      <CheckIcon className={cn("size-3.5 shrink-0", selected ? "text-fg" : "invisible")} />
    </button>
  );
}

/** The trigger's label: the chosen device's name and state. */
function Chosen({ machine, tray = false, unbounded = false }: { machine: MachineKey; tray?: boolean; unbounded?: boolean }) {
  const { t } = useTranslation();
  const info = useInfoOf(machine);
  const offline = info.state === "offline";
  return (
    <>
      {tray ? (
        <DesktopIcon
          aria-hidden="true"
          data-signal={offline ? "offline" : undefined}
          className={cn("size-4 shrink-0", offline ? "text-danger" : "text-faint")}
        />
      ) : (
        <DeviceDot state={info.state} />
      )}
      <span data-device-label="" className={cn("truncate", unbounded ? "min-w-0" : "max-w-40")}>
        {deviceLabel(info, t)}
      </span>
    </>
  );
}

/**
 * The page's devices behind a select-shaped trigger, for forms and panes.
 * `forStarting`: the choice is where something new starts, so a device that
 * cannot take it now (offline, not accepting this browser) is offered greyed
 * with the reason. `writable`: only devices this page can change something
 * on — another device shown read-only (the local app's gateway, S1-7) is
 * not offered, so nothing that is kept (a pane, a screen) names it. Renders
 * nothing on a page with one device unless `tray` is set (where it renders
 * the read-only device label in the composer tray).
 */
export function DevicePicker({
  value,
  onSelect,
  forStarting = false,
  writable = false,
  disabled = false,
  ghost = false,
  tray = false,
  unbounded = false,
  className,
}: {
  value: MachineKey;
  onSelect: (machine: MachineKey) => void;
  forStarting?: boolean;
  writable?: boolean;
  disabled?: boolean;
  /** A borderless trigger, for a composer's chips row (`ComposerSelect` ghost). */
  ghost?: boolean;
  /** Tray top-bar style (32px, rounded-sm, 4px inset inside the 8px tray). */
  tray?: boolean;
  /** Let the label use all available width inside its header slot instead of capping at 160px. */
  unbounded?: boolean;
  className?: string;
}) {
  const { t } = useTranslation();
  const listed = useOpenMachines();
  const machines = writable ? listed.filter((m) => !readOnlyHere(m)) : listed;
  const [open, setOpen] = useState(false);
  if (machines.length < 2) return null;
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        data-testid="device-picker"
        data-device={value}
        disabled={disabled}
        title={t("device")}
        aria-label={t("device")}
        className={cn(
          tray
            ? "group inline-flex h-8 max-w-44 min-w-0 shrink-[0.5] cursor-pointer items-center gap-1.5 overflow-hidden rounded-sm px-2.5 text-ui text-muted transition-colors hover:bg-hover hover:text-fg data-[popup-open]:bg-selected data-[popup-open]:text-fg max-md:px-1.5"
            : ghost
              ? cn(
                  "group flex h-6 max-w-full cursor-pointer items-center gap-1.5 rounded-sm pr-1 pl-1.5 font-mono text-2xs text-muted hover:bg-hover hover:text-fg data-[popup-open]:bg-selected data-[popup-open]:text-fg",
                  unbounded ? "min-w-0" : "shrink-0",
                )
              : "group flex h-8 max-w-full cursor-pointer items-center justify-between gap-2 rounded-sm border border-border-field bg-bg px-3 text-[13px] text-fg transition-colors hover:border-border-strong data-[popup-open]:border-fg max-md:h-10",
          "disabled:cursor-default disabled:border-border disabled:bg-raised disabled:text-faint",
          className,
        )}
      >
        <Chosen machine={value} tray={tray} unbounded={unbounded} />
        <CaretDownIcon
          className={cn(
            "shrink-0 text-faint transition-transform duration-150 ease-out group-data-[popup-open]:rotate-180",
            tray ? "size-3 max-md:hidden" : "size-3.5",
          )}
        />
      </PopoverTrigger>
      <BasePopover.Portal>
        <BasePopover.Positioner
          side={tray ? "top" : "bottom"}
          align="start"
          sideOffset={tray ? 10 : 4}
          collisionPadding={8}
          className="z-50 outline-none"
        >
          <BasePopover.Popup className="popup-motion max-h-[min(50vh,20rem)] min-w-[max(var(--anchor-width),16rem)] max-w-[min(100vw-2rem,20rem)] overflow-y-auto rounded-md border border-border-pop bg-pop p-px text-fg shadow-popover outline-none">
            <div data-testid="device-picker-list" className="flex flex-col">
              {tray && <div className="px-3 pt-2 pb-1 text-xs font-medium text-faint first-letter:uppercase">{t("device")}</div>}
              {machines.map((machine) => (
                <DeviceRow
                  key={machine}
                  machine={machine}
                  selected={machine === value}
                  forStarting={forStarting}
                  onSelect={() => {
                    setOpen(false);
                    if (machine !== value) onSelect(machine);
                  }}
                />
              ))}
            </div>
          </BasePopover.Popup>
        </BasePopover.Positioner>
      </BasePopover.Portal>
    </Popover>
  );
}
