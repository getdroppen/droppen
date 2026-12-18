import { cn } from "@/lib/cn";

export function Switch({
  on,
  blocked = false,
  title,
  label,
  onChange,
  testId,
  labelHidden = false,
  className,
}: {
  on: boolean;
  blocked?: boolean;
  title?: string;
  label: string;
  onChange: (on: boolean) => void;
  testId?: string;
  labelHidden?: boolean;
  className?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      aria-disabled={blocked || undefined}
      aria-label={label}
      title={title}
      data-testid={testId}
      data-audit-switch=""
      onClick={() => {
        if (!blocked) onChange(!on);
      }}
      className={cn(
        "flex h-7 shrink-0 items-center gap-2 px-1 font-mono text-2xs pointer-coarse:h-9",
        blocked ? "cursor-not-allowed text-faint" : "text-muted hover:text-fg",
        className,
      )}
    >
      <span
        aria-hidden="true"
        data-audit-switch-track=""
        className={cn(
          "relative inline-flex h-3.5 w-6 shrink-0 rounded-sm border",
          on ? "border-fg bg-fg" : "border-border-strong bg-bg",
          blocked && "opacity-40",
        )}
      >
        {/* At every font size the thumb sits 2px inside the track's edge (its 1px line, then 1px):
            pinned top, bottom and to one end, and square, so its corner is the track's less 2px. */}
        <span className={cn("absolute inset-y-px aspect-square rounded-thumb", on ? "right-px bg-bg" : "left-px bg-faint")} />
      </span>
      <span className={labelHidden ? "sr-only" : "max-sm:sr-only"}>{label}</span>
    </button>
  );
}
