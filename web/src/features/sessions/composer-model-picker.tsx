/*
 * Merged Model + Thinking Effort picker for the nested composer card.
 *
 * Combines the model list (plus custom model ID input when allowed) and the
 * model's thinking-effort segmented selector into a single 2C popover while
 * preserving full keyboard navigation (Arrow keys, Home/End, typeahead, Enter/
 * Space pick, Escape cancel, focus on active option, focus restoration to
 * trigger), server preference writes, and raw CLI effort identifiers.
 */
import { Popover as BasePopover } from "@base-ui/react/popover";
import { CaretDownIcon, CheckIcon, CpuIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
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

/** Find next index starting after `from` whose label begins with `char` (case-insensitive, wrapping). */
function nextTypeaheadIndex(labels: readonly string[], from: number, char: string): number {
  if (labels.length === 0) return -1;
  const needle = char.toLowerCase();
  const start = from >= 0 ? from : -1;
  for (let offset = 1; offset <= labels.length; offset++) {
    const idx = (start + offset) % labels.length;
    if (labels[idx]?.toLowerCase().startsWith(needle)) return idx;
  }
  return -1;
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
  const [highlightedModel, setHighlightedModel] = useState<number>(-1);
  const [highlightedEffort, setHighlightedEffort] = useState<number>(-1);
  const settled = useRef(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const modelRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const effortRefs = useRef<(HTMLButtonElement | null)[]>([]);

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

  // Latest option snapshot so the open-transition focus effect never depends on array identity.
  const latestFocus = useRef({ hasModels, hasEffort, options, activeModelId: activeModel.id, effortOptions, activeEffort });
  latestFocus.current = { hasModels, hasEffort, options, activeModelId: activeModel.id, effortOptions, activeEffort };

  // Move focus onto the active option when opened (matching Base UI Select semantics).
  useEffect(() => {
    if (!open) {
      setHighlightedModel(-1);
      setHighlightedEffort(-1);
      return;
    }
    const timer = setTimeout(() => {
      const snap = latestFocus.current;
      if (snap.hasModels) {
        const idx = Math.max(0, snap.options.findIndex((o) => o.value === snap.activeModelId));
        setHighlightedModel(idx);
        setHighlightedEffort(-1);
        modelRefs.current[idx]?.focus();
      } else if (snap.hasEffort && snap.activeEffort !== null) {
        const idx = Math.max(0, snap.effortOptions.indexOf(snap.activeEffort));
        setHighlightedEffort(idx);
        setHighlightedModel(-1);
        effortRefs.current[idx]?.focus();
      }
    }, 0);
    return () => clearTimeout(timer);
  }, [open]);

  const closeAndFocusTrigger = () => {
    setOpen(false);
    setTimeout(() => triggerRef.current?.focus(), 0);
  };

  const finishCustom = (raw: string | null) => {
    if (settled.current) return;
    settled.current = true;
    setDraft(null);
    const id = raw === null ? null : commitCustomModel(raw);
    if (id && id !== activeModel.id) onPickModel(id);
    setTimeout(() => triggerRef.current?.focus(), 0);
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
          finishCustom(e.key === "Enter" ? draft : null);
        }}
        onBlur={() => finishCustom(draft)}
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

  const focusModel = (idx: number) => {
    if (idx < 0 || idx >= options.length) return;
    setHighlightedModel(idx);
    setHighlightedEffort(-1);
    modelRefs.current[idx]?.focus();
  };

  const focusEffort = (idx: number) => {
    if (idx < 0 || idx >= effortOptions.length) return;
    setHighlightedEffort(idx);
    setHighlightedModel(-1);
    effortRefs.current[idx]?.focus();
  };

  const selectModel = (opt: (typeof options)[number], closeOnPick: boolean) => {
    if (opt.value === CUSTOM_MODEL) {
      setOpen(false);
      settled.current = false;
      setDraft(customId ?? "");
      return;
    }
    if (opt.value !== activeModel.id) onPickModel(opt.value);
    if (closeOnPick || !hasEffort) closeAndFocusTrigger();
  };

  const handleModelKeyDown = (e: React.KeyboardEvent, idx: number) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      focusModel(Math.min(options.length - 1, idx + 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      focusModel(Math.max(0, idx - 1));
    } else if (e.key === "Home") {
      e.preventDefault();
      focusModel(0);
    } else if (e.key === "End") {
      e.preventDefault();
      focusModel(options.length - 1);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      const opt = options[idx];
      if (opt) selectModel(opt, true);
    } else if (e.key === "Escape") {
      e.preventDefault();
      closeAndFocusTrigger();
    } else if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const match = nextTypeaheadIndex(options.map((o) => o.label), idx, e.key);
      if (match >= 0) {
        e.preventDefault();
        focusModel(match);
      }
    }
  };

  const handleEffortKeyDown = (e: React.KeyboardEvent, idx: number) => {
    if (e.key === "ArrowRight" || e.key === "ArrowDown") {
      e.preventDefault();
      focusEffort(Math.min(effortOptions.length - 1, idx + 1));
    } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
      e.preventDefault();
      focusEffort(Math.max(0, idx - 1));
    } else if (e.key === "Home") {
      e.preventDefault();
      focusEffort(0);
    } else if (e.key === "End") {
      e.preventDefault();
      focusEffort(effortOptions.length - 1);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      const rung = effortOptions[idx];
      if (rung && rung !== activeEffort) onPickEffort(rung);
      closeAndFocusTrigger();
    } else if (e.key === "Escape") {
      e.preventDefault();
      closeAndFocusTrigger();
    } else if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const match = nextTypeaheadIndex(effortOptions, idx, e.key);
      if (match >= 0) {
        e.preventDefault();
        focusEffort(match);
      }
    }
  };

  const activeEffortIdx = hasEffort ? Math.max(0, effortOptions.indexOf(activeEffort)) : 0;

  return (
    <BasePopover.Root open={open} onOpenChange={setOpen}>
      <BasePopover.Trigger
        ref={triggerRef}
        type="button"
        disabled={disabled}
        data-chip="model-effort"
        aria-label={t("model")}
        aria-description={triggerTitle}
        title={triggerTitle}
        onKeyDown={(e) => {
          if (disabled || open) return;
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            setOpen(true);
          }
        }}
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
      </BasePopover.Trigger>
      <BasePopover.Portal>
        <BasePopover.Positioner side="top" align="start" sideOffset={6} collisionPadding={8} className="z-50 outline-none">
          <BasePopover.Popup
            data-composer-model-popover=""
            initialFocus={false}
            finalFocus={triggerRef}
            className="popup-motion max-h-[min(var(--available-height),24rem)] w-72 max-w-[min(var(--available-width),calc(100vw-1rem))] overflow-y-auto overscroll-contain rounded-md border border-border-pop bg-pop p-px text-fg shadow-popover outline-none"
          >
            {hasModels && (
              <div role="listbox" aria-label={t("model")} className="flex flex-col">
                <div className="px-3 pt-2 pb-1 text-xs font-medium text-faint first-letter:uppercase">{t("model")}</div>
                {options.map((opt, idx) => {
                  const selected = opt.value === activeModel.id;
                  const highlighted = idx === highlightedModel;
                  const isCustomEntry = opt.value === CUSTOM_MODEL;
                  const tabStop = highlightedModel >= 0 ? idx === highlightedModel : selected || (idx === 0 && !options.some((o) => o.value === activeModel.id));
                  return (
                    <button
                      key={opt.value}
                      ref={(el) => {
                        modelRefs.current[idx] = el;
                      }}
                      type="button"
                      role="option"
                      aria-selected={selected}
                      data-selected={selected ? "" : undefined}
                      data-highlighted={highlighted ? "" : undefined}
                      tabIndex={tabStop ? 0 : -1}
                      onFocus={() => setHighlightedModel(idx)}
                      onMouseEnter={() => setHighlightedModel(idx)}
                      onKeyDown={(e) => handleModelKeyDown(e, idx)}
                      onClick={() => selectModel(opt, false)}
                      className={cn(
                        "flex min-h-8 w-full cursor-pointer items-center gap-2 rounded-sm px-[11px] py-1 text-left text-ui transition-colors pointer-coarse:min-h-11",
                        selected ? "bg-selected font-medium text-fg" : highlighted ? "bg-hover text-fg" : "text-muted hover:bg-hover hover:text-fg",
                        isCustomEntry && "text-faint",
                      )}
                    >
                      <span className="min-w-0 flex-1 truncate">{opt.label}</span>
                      <CheckIcon aria-hidden="true" className={cn("size-3.5 shrink-0 text-fg", !selected && "invisible")} />
                    </button>
                  );
                })}
              </div>
            )}
            {hasModels && hasEffort && <div className="my-1 h-px bg-border" />}
            {hasEffort && (
              <div className="flex flex-col">
                <div className="px-3 pt-1.5 pb-1.5 text-xs font-medium text-faint first-letter:uppercase">{t("effort")}</div>
                <div role="radiogroup" aria-label={t("effort")} className={cn("grid gap-1", effortCols)}>
                  {effortOptions.map((rung, idx) => {
                    const selected = rung === activeEffort;
                    const highlighted = idx === highlightedEffort;
                    const tabStop = highlightedEffort >= 0 ? idx === highlightedEffort : idx === activeEffortIdx;
                    return (
                      <button
                        key={rung}
                        ref={(el) => {
                          effortRefs.current[idx] = el;
                        }}
                        type="button"
                        role="radio"
                        aria-checked={selected}
                        data-selected={selected ? "" : undefined}
                        data-highlighted={highlighted ? "" : undefined}
                        data-effort-option={rung}
                        tabIndex={tabStop ? 0 : -1}
                        onFocus={() => setHighlightedEffort(idx)}
                        onMouseEnter={() => setHighlightedEffort(idx)}
                        onKeyDown={(e) => handleEffortKeyDown(e, idx)}
                        onClick={() => {
                          if (rung !== activeEffort) onPickEffort(rung);
                        }}
                        className={cn(
                          "flex h-12 cursor-pointer flex-col items-center justify-center gap-1.5 rounded-sm border px-1 font-mono text-xs transition-colors",
                          selected
                            ? "border-border-strong bg-selected font-medium text-fg"
                            : highlighted
                              ? "border-border bg-hover text-fg"
                              : "border-border text-muted hover:bg-hover hover:text-fg",
                        )}
                      >
                        <EffortMeter effort={rung} options={effortOptions} active={selected} />
                        <span className="truncate">{rung}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </BasePopover.Popup>
        </BasePopover.Positioner>
      </BasePopover.Portal>
    </BasePopover.Root>
  );
}
