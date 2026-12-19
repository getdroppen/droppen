/*
 * Merged Model + Thinking Effort picker for the nested composer card.
 *
 * Combines the model list (plus custom model ID input when allowed) and the
 * model's thinking-effort segmented selector into a single 2C popover built on
 * Base UI's native `Select` (`@base-ui/react/select`) for both groups so closed
 * and open typeahead (selected-item start, rapid cycling, prefix accumulation,
 * miss-clears-prefix, 750ms auto-reset), arrow/Home/End navigation, keyboard
 * scroll-into-view (`block: "nearest"`), hover `preventScroll` focus sync, and
 * focus restoration match Base UI `Select` semantics verbatim.
 */
import { Select as BaseSelect } from "@base-ui/react/select";
import { CaretDownIcon, CheckIcon, CpuIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { GlyphIcon } from "@/components/glyph";
import { cliGlyph } from "@/components/source-icon";
import { cn } from "@/lib/cn";
import { isImeKeydown } from "@/lib/ime";
import { commitCustomModel, CUSTOM_MODEL, modelOptions } from "./composer-controls";

type ModelInfo = components["schemas"]["ModelInfo"];
type Source = components["schemas"]["Source"];

/** Map an effort rung to how many of the 4 meter bars should be lit. */
function meterLevel(effort: string, options: readonly string[]): number {
  const count = options.length;
  if (count <= 0) return 0;
  const idx = options.indexOf(effort);
  if (idx < 0) return 1;
  if (count === 1) return 4;
  return Math.max(1, Math.min(4, Math.ceil(((idx + 1) / count) * 4)));
}

const EFFORT_SHORT: Record<string, string> = {
  low: "L",
  medium: "M",
  high: "H",
  xhigh: "XH",
  max: "MAX",
  ultra: "U",
};

/** Compact effort abbreviation for narrow (< 768px) triggers so all 5 rungs stay distinguishable. */
export function shortEffortLabel(effort: string): string {
  return EFFORT_SHORT[effort.toLowerCase()] ?? effort.slice(0, 2).toUpperCase();
}

const BAR_HEIGHTS = ["h-[5px]", "h-[7px]", "h-[9px]", "h-[12px]"] as const;

/** Four rising neutral signal bars showing thinking effort at a glance (V1/V4 compliant). */
export function EffortMeter({
  effort,
  options,
  active = false,
}: {
  effort: string;
  options: readonly string[];
  active?: boolean;
}) {
  const level = meterLevel(effort, options);
  return (
    <span
      aria-hidden="true"
      data-effort-meter={effort}
      data-effort-level={level}
      className="inline-flex h-3 shrink-0 items-end gap-[2px]"
    >
      {BAR_HEIGHTS.map((h, i) => (
        <span
          key={h}
          data-bar-lit={i < level ? "true" : "false"}
          className={cn("block w-[3px]", h, i < level ? (active ? "bg-fg" : "bg-fg/75") : "bg-border-strong/60")}
        />
      ))}
    </span>
  );
}

/** Map horizontal arrows in the effort grid onto vertical arrows handled by Base UI `Select`'s list navigation. */
function handleEffortGridKeyDown(e: React.KeyboardEvent, stopShiftTab = false) {
  if (stopShiftTab && e.key === "Tab" && e.shiftKey) {
    // Let native browser Shift+Tab move focus back to the model listbox instead of letting
    // the inner Select's useListNavigation stopEvent() and treat it as a submenu close.
    e.stopPropagation();
    return;
  }
  if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
    e.preventDefault();
    e.stopPropagation();
    const mapped = e.key === "ArrowRight" ? "ArrowDown" : "ArrowUp";
    e.target.dispatchEvent(new KeyboardEvent("keydown", { key: mapped, bubbles: true, cancelable: true }));
  }
}

/**
 * Effort radiogroup backed by Base UI `Select` (`@base-ui/react/select`) when
 * mounted inline inside the merged Model + Effort popover.
 *
 * Rendered as a React sibling of the outer `BaseSelect.Portal` and portaled via
 * `createPortal` into the popover slot so `usePortalContext()` stays `null`
 * (preventing duplicate focus-guard collisions) while inheriting Base UI's full
 * native `useTypeahead` (selected-item start, rapid cycling, prefix accumulation,
 * miss-clears-prefix, 750ms auto-reset), `useListNavigation`, keyboard
 * `scrollIntoView({ block: "nearest" })`, and hover `preventScroll` focus sync.
 */
function InlineEffortSelect({
  effortOptions,
  activeEffort,
  effortCols,
  onPickEffort,
  onCloseOuter,
  onUserInteract,
}: {
  effortOptions: readonly string[];
  activeEffort: string;
  effortCols: string;
  onPickEffort: (effort: string) => void;
  onCloseOuter: () => void;
  onUserInteract: () => void;
}) {
  const { t } = useTranslation();
  const [focusedRung, setFocusedRung] = useState<string | null>(null);
  const lastInputRef = useRef<"keyboard" | "pointer">("pointer");
  const safeFocused = focusedRung && effortOptions.includes(focusedRung) ? focusedRung : null;
  const tabRung = safeFocused ?? (effortOptions.includes(activeEffort) ? activeEffort : (effortOptions[0] ?? null));

  return (
    <BaseSelect.Root
      open
      modal={false}
      value={activeEffort}
      onOpenChange={(nextOpen, details) => {
        if (!nextOpen) {
          if (details.reason === "escape-key" || (details.reason === "item-press" && lastInputRef.current === "keyboard")) {
            onCloseOuter();
          }
          details.cancel();
        }
      }}
      onValueChange={(next) => {
        if (next && next !== activeEffort) onPickEffort(next);
      }}
    >
      <BaseSelect.Positioner
        alignItemWithTrigger={false}
        disableAnchorTracking
        className="!static !inset-auto !transform-none"
        style={{ position: "static", transform: "none" }}
      >
        <BaseSelect.Popup
          finalFocus={false}
          onPointerDown={() => {
            lastInputRef.current = "pointer";
            onUserInteract();
          }}
          onMouseMove={() => onUserInteract()}
          onKeyDown={(e) => {
            lastInputRef.current = "keyboard";
            onUserInteract();
            if (e.key !== "Tab") e.stopPropagation();
          }}
          className="flex flex-col outline-none"
        >
          <div className="px-3 pt-1.5 pb-1.5 text-xs font-medium text-faint first-letter:uppercase">{t("effort")}</div>
          <BaseSelect.List
            role="radiogroup"
            aria-label={t("effort")}
            onKeyDown={(e) => handleEffortGridKeyDown(e, true)}
            className={cn("grid gap-1", effortCols)}
          >
            {effortOptions.map((rung) => {
              const selected = rung === activeEffort;
              return (
                <BaseSelect.Item
                  key={rung}
                  value={rung}
                  label={rung}
                  role="radio"
                  aria-checked={selected}
                  aria-selected={undefined}
                  data-effort-option={rung}
                  tabIndex={rung === tabRung ? 0 : -1}
                  onFocus={() => setFocusedRung(rung)}
                  onMouseEnter={() => setFocusedRung(rung)}
                  className={cn(
                    "flex h-12 cursor-pointer flex-col items-center justify-center gap-1.5 rounded-sm border px-1 font-mono text-xs outline-none transition-colors select-none",
                    "data-[selected]:border-border-strong data-[selected]:bg-selected data-[selected]:font-medium data-[selected]:text-fg",
                    "not-data-[selected]:border-border not-data-[selected]:text-muted data-[highlighted]:not-data-[selected]:bg-hover data-[highlighted]:not-data-[selected]:text-fg",
                  )}
                >
                  <EffortMeter effort={rung} options={effortOptions} active={selected} />
                  <BaseSelect.ItemText className="truncate">{rung}</BaseSelect.ItemText>
                </BaseSelect.Item>
              );
            })}
          </BaseSelect.List>
        </BaseSelect.Popup>
      </BaseSelect.Positioner>
    </BaseSelect.Root>
  );
}

/**
 * Single chip + unified popover for choosing both model and thinking effort.
 *
 * The popover uses `p-px` inside a 1px `border-border-pop` `rounded-md` (6px)
 * shell so every `rounded-sm` (4px) model row and bottom effort cell sits
 * exactly 2px inside the outer frame (`6 = 4 + 2` concentric).
 */
export function ModelEffortPicker({
  source,
  models,
  activeModel,
  customId,
  onPickModel,
  effortOptions,
  activeEffort,
  onPickEffort,
  allowCustom = true,
  hideIcon = false,
  disabled = false,
}: {
  source: Source;
  models: ModelInfo[];
  activeModel: ModelInfo;
  customId: string | null;
  onPickModel: (id: string) => void;
  effortOptions: readonly string[];
  activeEffort: string | null;
  onPickEffort: (effort: string) => void;
  allowCustom?: boolean;
  /** Hide the leading agent/CPU glyph when an adjacent agent selector already shows it. */
  hideIcon?: boolean;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState<string | null>(null);
  const [effortSlotEl, setEffortSlotEl] = useState<HTMLDivElement | null>(null);
  const [focusedModelVal, setFocusedModelVal] = useState<string | null>(null);
  const settled = useRef(false);
  const pendingCustomRef = useRef(false);
  const lastModelInputRef = useRef<"keyboard" | "pointer">("pointer");
  const effortInteractedRef = useRef(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const modelListRef = useRef<HTMLDivElement>(null);

  const hasModels = models.length > 0;
  const hasEffort = activeEffort !== null && effortOptions.length > 0;
  const listed = modelOptions(models, customId, { custom: t("custom…"), marker: t("custom") });
  const options = allowCustom ? listed : listed.filter((option) => option.value !== CUSTOM_MODEL);

  const editing = draft !== null;
  useEffect(() => {
    if (!editing) return;
    const timer = setTimeout(() => inputRef.current?.focus(), 0);
    return () => clearTimeout(timer);
  }, [editing]);

  // Keep initial focus anchored on the active model option when opening the merged popover
  // (preventing InlineEffortSelect's first-mount focus manager from overtaking it before the user
  // Tabs/hovers/clicks into the effort group).
  useEffect(() => {
    if (!open) {
      setFocusedModelVal(null);
      effortInteractedRef.current = false;
      return;
    }
    if (!hasModels || !hasEffort) return;
    const onDocTab = (e: KeyboardEvent) => {
      if (e.key === "Tab") effortInteractedRef.current = true;
    };
    document.addEventListener("keydown", onDocTab, true);
    const keepModelFocused = () => {
      if (effortInteractedRef.current) return;
      const list = modelListRef.current;
      if (!list) return;
      const activeEl = document.activeElement;
      if (activeEl && list.contains(activeEl)) return;
      const selectedEl = list.querySelector<HTMLElement>('[role="option"][data-selected]') ?? list.querySelector<HTMLElement>('[role="option"]');
      selectedEl?.focus();
    };
    const f1 = requestAnimationFrame(() => {
      keepModelFocused();
      f2 = requestAnimationFrame(keepModelFocused);
    });
    let f2 = 0;
    return () => {
      document.removeEventListener("keydown", onDocTab, true);
      cancelAnimationFrame(f1);
      cancelAnimationFrame(f2);
    };
  }, [open, hasModels, hasEffort, effortSlotEl]);

  const finishCustom = (raw: string | null, restoreFocus: boolean) => {
    if (settled.current) return;
    settled.current = true;
    setDraft(null);
    const id = raw === null ? null : commitCustomModel(raw);
    if (id && id !== activeModel.id) onPickModel(id);
    if (restoreFocus) setTimeout(() => triggerRef.current?.focus(), 0);
  };

  if (!hasModels && !hasEffort) return null;

  if (draft !== null) {
    return (
      <input
        ref={inputRef}
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if ((e.key !== "Enter" && e.key !== "Escape") || isImeKeydown(e)) return;
          e.preventDefault();
          finishCustom(e.key === "Enter" ? draft : null, true);
        }}
        onBlur={() => finishCustom(draft, false)}
        autoComplete="off"
        spellCheck={false}
        aria-label={t("custom model id")}
        placeholder="GLM-4.6 / claude-opus-5 …"
        className="h-7.5 w-36 min-w-24 max-w-full shrink rounded-sm border border-fg bg-bg px-2 font-mono text-xs text-fg placeholder:text-dim focus:outline-none"
      />
    );
  }

  const activeModelLabel = activeModel.label ?? activeModel.id;
  const triggerTitle = hasEffort
    ? `${t("model")}: ${activeModelLabel} · ${t("effort")}: ${activeEffort}`
    : `${t("model")}: ${activeModelLabel}`;
  const effortCols =
    effortOptions.length <= 2
      ? "grid-cols-2"
      : effortOptions.length === 3
        ? "grid-cols-3"
        : effortOptions.length === 4
          ? "grid-cols-4"
          : "grid-cols-3";

  const triggerEl = (
    <BaseSelect.Trigger
      ref={triggerRef}
      type="button"
      disabled={disabled}
      data-chip="model-effort"
      aria-label={t("model")}
      aria-description={triggerTitle}
      title={triggerTitle}
      className="group inline-flex h-7.5 min-w-0 max-w-full shrink cursor-pointer items-center gap-1.5 rounded-sm px-2.5 text-left text-ui text-muted transition-colors hover:bg-hover hover:text-fg data-[popup-open]:bg-selected data-[popup-open]:text-fg disabled:cursor-default disabled:opacity-40 max-md:px-2"
    >
      {!hideIcon &&
        (source !== "acp" ? (
          <GlyphIcon glyph={cliGlyph(source)} className="size-3.5 shrink-0 text-muted" />
        ) : (
          <CpuIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted" />
        ))}
      {hasModels && <span data-model-value="" className="min-w-0 truncate font-medium text-fg">{activeModelLabel}</span>}
      {hasEffort && (
        <>
          <span data-effort-value="" className="shrink-0 font-mono text-xs text-faint max-md:hidden">
            {activeEffort}
          </span>
          <span data-effort-short="" aria-hidden="true" className="shrink-0 font-mono text-2xs text-faint md:hidden">
            {shortEffortLabel(activeEffort)}
          </span>
          <EffortMeter effort={activeEffort} options={effortOptions} />
        </>
      )}
      <CaretDownIcon
        aria-hidden="true"
        className="size-3 shrink-0 text-faint transition-transform duration-150 ease-out group-data-[popup-open]:rotate-180"
      />
    </BaseSelect.Trigger>
  );

  // Effort-only mode (no models): single native Base UI Select with radiogroup semantics.
  if (!hasModels && hasEffort) {
    return (
      <BaseSelect.Root
        open={open}
        onOpenChange={setOpen}
        modal={false}
        value={activeEffort}
        disabled={disabled}
        onValueChange={(next) => {
          if (next && next !== activeEffort) onPickEffort(next);
        }}
      >
        {triggerEl}
        <BaseSelect.Portal>
          <BaseSelect.Positioner
            side="top"
            align="start"
            sideOffset={6}
            collisionPadding={8}
            alignItemWithTrigger={false}
            className="z-50 outline-none"
          >
            <BaseSelect.Popup
              data-composer-model-popover=""
              className="popup-motion max-h-[min(var(--available-height),24rem)] w-72 max-w-[min(var(--available-width),calc(100vw-1rem))] overflow-y-auto overscroll-contain rounded-md border border-border-pop bg-pop p-px text-fg shadow-popover outline-none"
            >
              <div className="flex flex-col">
                <div className="px-3 pt-1.5 pb-1.5 text-xs font-medium text-faint first-letter:uppercase">{t("effort")}</div>
                <BaseSelect.List
                  role="radiogroup"
                  aria-label={t("effort")}
                  onKeyDown={(e) => handleEffortGridKeyDown(e, false)}
                  className={cn("grid gap-1", effortCols)}
                >
                  {effortOptions.map((rung) => {
                    const selected = rung === activeEffort;
                    return (
                      <BaseSelect.Item
                        key={rung}
                        value={rung}
                        label={rung}
                        role="radio"
                        aria-checked={selected}
                        aria-selected={undefined}
                        data-effort-option={rung}
                        className={cn(
                          "flex h-12 cursor-pointer flex-col items-center justify-center gap-1.5 rounded-sm border px-1 font-mono text-xs outline-none transition-colors select-none",
                          "data-[selected]:border-border-strong data-[selected]:bg-selected data-[selected]:font-medium data-[selected]:text-fg",
                          "not-data-[selected]:border-border not-data-[selected]:text-muted data-[highlighted]:not-data-[selected]:bg-hover data-[highlighted]:not-data-[selected]:text-fg",
                        )}
                      >
                        <EffortMeter effort={rung} options={effortOptions} active={selected} />
                        <BaseSelect.ItemText className="truncate">{rung}</BaseSelect.ItemText>
                      </BaseSelect.Item>
                    );
                  })}
                </BaseSelect.List>
              </div>
            </BaseSelect.Popup>
          </BaseSelect.Positioner>
        </BaseSelect.Portal>
      </BaseSelect.Root>
    );
  }

  const safeFocusedModel = focusedModelVal && options.some((o) => o.value === focusedModelVal) ? focusedModelVal : null;
  const modelTabValue = safeFocusedModel ?? (options.some((o) => o.value === activeModel.id) ? activeModel.id : (options[0]?.value ?? null));

  const closeFromEffort = () => {
    setOpen(false);
    setTimeout(() => triggerRef.current?.focus(), 0);
  };

  return (
    <>
      {hasEffort &&
        effortSlotEl &&
        createPortal(
          <InlineEffortSelect
            effortOptions={effortOptions}
            activeEffort={activeEffort}
            effortCols={effortCols}
            onPickEffort={onPickEffort}
            onCloseOuter={closeFromEffort}
            onUserInteract={() => {
              effortInteractedRef.current = true;
            }}
          />,
          effortSlotEl,
        )}
      <BaseSelect.Root
        open={open}
        modal={false}
        value={activeModel.id}
        disabled={disabled}
        onOpenChange={(nextOpen, details) => {
          if (!nextOpen && details.reason === "item-press") {
            const enteringCustom = pendingCustomRef.current;
            pendingCustomRef.current = false;
            if (!enteringCustom && hasEffort && lastModelInputRef.current === "pointer") {
              details.cancel();
              return;
            }
          }
          setOpen(nextOpen);
        }}
        onValueChange={(next) => {
          if (next === CUSTOM_MODEL) {
            pendingCustomRef.current = true;
            setOpen(false);
            settled.current = false;
            setDraft(customId ?? "");
            return;
          }
          if (next && next !== activeModel.id) onPickModel(next);
        }}
      >
        {triggerEl}
        <BaseSelect.Portal>
          <BaseSelect.Positioner
            side="top"
            align="start"
            sideOffset={6}
            collisionPadding={8}
            alignItemWithTrigger={false}
            className="z-50 outline-none"
          >
            <BaseSelect.Popup
              data-composer-model-popover=""
              className="popup-motion max-h-[min(var(--available-height),24rem)] w-72 max-w-[min(var(--available-width),calc(100vw-1rem))] overflow-y-auto overscroll-contain rounded-md border border-border-pop bg-pop p-px text-fg shadow-popover outline-none"
            >
              <div className="px-3 pt-2 pb-1 text-xs font-medium text-faint first-letter:uppercase">{t("model")}</div>
              <BaseSelect.List
                ref={modelListRef}
                role="listbox"
                aria-label={t("model")}
                onPointerDown={() => {
                  lastModelInputRef.current = "pointer";
                }}
                onKeyDown={() => {
                  lastModelInputRef.current = "keyboard";
                }}
                className="flex flex-col"
              >
                {options.map((opt) => {
                  const selected = opt.value === activeModel.id;
                  const isCustomEntry = opt.value === CUSTOM_MODEL;
                  return (
                    <BaseSelect.Item
                      key={opt.value}
                      value={opt.value}
                      label={opt.label}
                      tabIndex={open && opt.value === modelTabValue ? 0 : -1}
                      onFocus={() => setFocusedModelVal(opt.value)}
                      onMouseEnter={() => setFocusedModelVal(opt.value)}
                      className={cn(
                        "flex min-h-8 w-full cursor-pointer items-center gap-2 rounded-sm px-[11px] py-1 text-left text-ui outline-none transition-colors select-none pointer-coarse:min-h-11",
                        "data-[selected]:bg-selected data-[selected]:font-medium data-[selected]:text-fg",
                        "not-data-[selected]:text-muted data-[highlighted]:not-data-[selected]:bg-hover data-[highlighted]:not-data-[selected]:text-fg",
                        isCustomEntry && "not-data-[selected]:text-faint",
                      )}
                    >
                      <BaseSelect.ItemText className="min-w-0 flex-1 truncate">{opt.label}</BaseSelect.ItemText>
                      <CheckIcon aria-hidden="true" className={cn("size-3.5 shrink-0 text-fg", !selected && "invisible")} />
                    </BaseSelect.Item>
                  );
                })}
              </BaseSelect.List>
              {hasEffort && <div className="my-1 h-px bg-border" />}
              {hasEffort && <div ref={setEffortSlotEl} className="flex flex-col" />}
            </BaseSelect.Popup>
          </BaseSelect.Positioner>
        </BaseSelect.Portal>
      </BaseSelect.Root>
    </>
  );
}
