/*
 * Merged Model + Thinking Effort picker for the nested composer card.
 *
 * Combines the model list (plus custom model ID input when allowed) and the
 * model's thinking-effort segmented selector into a single 2C popover while
 * preserving the exact selection values, server preference writes, raw CLI
 * effort identifiers, and keyboard navigation.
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
  return Math.max(1, Math.min(4, Math.round(((idx + 1) / count) * 4)));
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
    <span aria-hidden="true" className="inline-flex h-3 shrink-0 items-end gap-[2px]">
      {BAR_HEIGHTS.map((h, i) => (
        <span
          key={h}
          className={cn("block w-[3px]", h, i < level ? (active ? "bg-fg" : "bg-fg/75") : "bg-border-strong/60")}
        />
      ))}
    </span>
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
  const settled = useRef(false);
  const inputRef = useRef<HTMLInputElement>(null);

  const editing = draft !== null;
  useEffect(() => {
    if (!editing) return;
    const timer = setTimeout(() => inputRef.current?.focus(), 0);
    return () => clearTimeout(timer);
  }, [editing]);

  const finishCustom = (raw: string | null) => {
    if (settled.current) return;
    settled.current = true;
    setDraft(null);
    const id = raw === null ? null : commitCustomModel(raw);
    if (id && id !== activeModel.id) onPickModel(id);
  };

  const hasModels = models.length > 0;
  const hasEffort = activeEffort !== null && effortOptions.length > 0;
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
        className="h-7.5 w-44 min-w-0 shrink-0 rounded-sm border border-fg bg-bg px-2 font-mono text-xs text-fg placeholder:text-dim focus:outline-none"
      />
    );
  }

  const listed = modelOptions(models, customId, { custom: t("custom…"), marker: t("custom") });
  const options = allowCustom ? listed : listed.filter((option) => option.value !== CUSTOM_MODEL);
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

  return (
    <BasePopover.Root open={open} onOpenChange={setOpen}>
      <BasePopover.Trigger
        type="button"
        disabled={disabled}
        data-chip="model-effort"
        aria-label={t("model")}
        title={triggerTitle}
        className="group inline-flex h-7.5 min-w-0 shrink cursor-pointer items-center gap-1.5 rounded-sm px-2.5 text-left text-ui text-muted transition-colors hover:bg-hover hover:text-fg data-[popup-open]:bg-selected data-[popup-open]:text-fg disabled:cursor-default disabled:opacity-40 max-md:px-2"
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
            className="popup-motion max-h-[min(var(--available-height),24rem)] w-72 max-w-[min(var(--available-width),calc(100vw-1rem))] overflow-y-auto overscroll-contain rounded-md border border-border-pop bg-pop p-px text-fg shadow-popover outline-none"
          >
            {hasModels && (
              <div role="listbox" aria-label={t("model")} className="flex flex-col">
                <div className="px-3 pt-2 pb-1 text-xs font-medium text-faint first-letter:uppercase">{t("model")}</div>
                {options.map((opt) => {
                  const selected = opt.value === activeModel.id;
                  const isCustomEntry = opt.value === CUSTOM_MODEL;
                  return (
                    <button
                      key={opt.value}
                      type="button"
                      role="option"
                      aria-selected={selected}
                      onClick={() => {
                        if (isCustomEntry) {
                          setOpen(false);
                          settled.current = false;
                          setDraft(customId ?? "");
                          return;
                        }
                        if (opt.value !== activeModel.id) onPickModel(opt.value);
                        if (!hasEffort) setOpen(false);
                      }}
                      className={cn(
                        "flex min-h-8 w-full cursor-pointer items-center gap-2 rounded-sm px-[11px] py-1 text-left text-ui transition-colors pointer-coarse:min-h-11",
                        selected ? "bg-selected font-medium text-fg" : "text-muted hover:bg-hover hover:text-fg",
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
                  {effortOptions.map((rung) => {
                    const selected = rung === activeEffort;
                    return (
                      <button
                        key={rung}
                        type="button"
                        role="radio"
                        aria-checked={selected}
                        data-effort-option={rung}
                        onClick={() => {
                          if (rung !== activeEffort) onPickEffort(rung);
                        }}
                        className={cn(
                          "flex h-12 cursor-pointer flex-col items-center justify-center gap-1.5 rounded-sm border px-1 font-mono text-xs transition-colors",
                          selected
                            ? "border-border-strong bg-selected font-medium text-fg"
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
