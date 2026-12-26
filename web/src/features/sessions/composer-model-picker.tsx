/*
 * Independent 2C Model and Thinking Effort chips for the nested composer card.
 *
 * Both chips use Base UI's native `Select` (`components/ui/select.tsx`, via
 * `ModelSelect` for models and `Select` + `SelectTrigger` + `SelectContent` +
 * `SelectItem` for effort) so every main-branch keyboard and typeahead
 * behavior works verbatim: independent Tab stops, closed-trigger typeahead
 * commit, miss-clears-prefix, 750ms auto-reset, keyboard scroll-into-view
 * (`block: "nearest"`), hover `preventScroll` focus sync, and custom model ID
 * input.
 */
import { CpuIcon, type Icon, type IconProps } from "@phosphor-icons/react";
import { forwardRef, memo, useId } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { GlyphIcon } from "@/components/glyph";
import { cliGlyph } from "@/components/source-icon";
import { Select, SelectContent, SelectItem, SelectTrigger, useLatest, useStableOptions } from "@/components/ui/select";
import { cn } from "@/lib/cn";
import { ModelSelect } from "./composer-controls";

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

const ClaudeGlyphIcon: Icon = forwardRef<SVGSVGElement, IconProps>(function ClaudeGlyphIcon({ className }, _ref) {
  return <GlyphIcon glyph={cliGlyph("claude")} className={cn("size-3.5 shrink-0 text-muted", className)} />;
});
const CodexGlyphIcon: Icon = forwardRef<SVGSVGElement, IconProps>(function CodexGlyphIcon({ className }, _ref) {
  return <GlyphIcon glyph={cliGlyph("codex")} className={cn("size-3.5 shrink-0 text-muted", className)} />;
});
const AgyGlyphIcon: Icon = forwardRef<SVGSVGElement, IconProps>(function AgyGlyphIcon({ className }, _ref) {
  return <GlyphIcon glyph={cliGlyph("agy")} className={cn("size-3.5 shrink-0 text-muted", className)} />;
});

const CLI_GLYPH_ICONS: Partial<Record<Source, Icon>> = {
  claude: ClaudeGlyphIcon,
  codex: CodexGlyphIcon,
  agy: AgyGlyphIcon,
};

/**
 * 2C model chip wrapping main's `ModelSelect` (native Base UI `Select` + custom
 * model ID input), aligned with `ComposerPermissionChip` (`h-7.5`, 4px corners,
 * 6px concentric popup) and explicitly shrinkable at 390px.
 */
export function ComposerModelChip({
  source,
  models,
  value,
  customId,
  onChange,
  allowCustom = true,
  loading = false,
  hideIcon = false,
}: {
  source: Source;
  models: ModelInfo[];
  value: string;
  customId: string | null;
  onChange: (id: string) => void;
  allowCustom?: boolean;
  loading?: boolean;
  /** Hide the leading CLI/CPU icon when an adjacent agent selector already shows it. */
  hideIcon?: boolean;
}) {
  const icon = hideIcon ? null : (CLI_GLYPH_ICONS[source] ?? CpuIcon);
  return (
    <ModelSelect
      ghost
      models={models}
      value={value}
      customId={customId}
      onChange={onChange}
      allowCustom={allowCustom}
      loading={loading}
      icon={icon}
      className="h-7.5 min-w-0 max-w-full shrink gap-1.5 rounded-sm px-2.5 font-sans font-medium text-fg max-md:gap-1 max-md:px-1.5"
    />
  );
}

/**
 * 2C thinking-effort chip backed by Base UI's native `Select` (`components/ui/select.tsx`),
 * matching `ComposerPermissionChip`'s 30px height, 4px chip / 6px popup radii,
 * and upward collision-aware `SelectContent`.
 *
 * Below `768px`, the full raw identifier is hidden visually and replaced via CSS
 * `::before` with `shortEffortLabel` (`L`/`M`/`H`/`XH`/`MAX`) so the trigger
 * stays compact while keeping exact raw `.textContent` and accessible naming.
 */
export function ComposerEffortChip({
  value,
  options,
  onChange,
  disabled = false,
}: {
  value: string;
  options: readonly string[];
  onChange: (effort: string) => void;
  disabled?: boolean;
}) {
  const items = useStableOptions(options.map((rung) => ({ value: rung, label: rung })));
  const pick = useLatest(onChange);
  return <ComposerEffortChipView value={value} options={options} items={items} onChange={pick} disabled={disabled} />;
}

const ComposerEffortChipView = memo(function ComposerEffortChipView({
  value,
  options,
  items,
  onChange,
  disabled,
}: {
  value: string;
  options: readonly string[];
  items: readonly { value: string; label: string }[];
  onChange: (effort: string) => void;
  disabled: boolean;
}) {
  const { t } = useTranslation();
  const label = t("effort");
  const descId = useId();
  // Remount Base UI Select when the rung catalog changes (e.g. models finish loading
  // or switching models) so closed-trigger `selectedIndex` stays synced with `value`.
  return (
    <>
      <Select
        key={options.join("\u0000")}
        value={value}
        items={items}
        disabled={disabled}
        onValueChange={(next) => {
          if (next !== null && next !== value) onChange(next);
        }}
      >
        <SelectTrigger
          variant="chip"
          aria-label={label}
          aria-describedby={descId}
          title={`${label}: ${value}`}
          iconClassName="max-md:hidden"
          className="h-7.5 shrink-0 gap-1.5 rounded-sm px-2.5 font-sans font-normal text-fg data-[popup-open]:bg-selected max-md:gap-1 max-md:px-1.5"
        >
          <EffortMeter effort={value} options={options} />
          <span
            aria-hidden="true"
            data-effort-short={shortEffortLabel(value)}
            className="hidden font-mono text-2xs text-muted max-md:inline max-md:before:content-[attr(data-effort-short)]"
          />
          <span data-effort-value="" className="font-mono text-xs text-muted max-md:sr-only">
            {value}
          </span>
        </SelectTrigger>
        <SelectContent variant="chip">
          {items.map((o) => {
            const selected = o.value === value;
            return (
              <SelectItem key={o.value} value={o.value}>
                <span className="flex min-w-0 items-center gap-2">
                  <EffortMeter effort={o.value} options={options} active={selected} />
                  <span className="min-w-0 truncate">{o.label}</span>
                </span>
              </SelectItem>
            );
          })}
        </SelectContent>
      </Select>
      <span id={descId} className="sr-only">
        {value}
      </span>
    </>
  );
});
