import { useQuery } from "@tanstack/react-query";
import { ListChecksIcon, StackIcon } from "@phosphor-icons/react";
import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { cn } from "@/lib/cn";
import { formatInt } from "@/lib/format";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";

type Source = components["schemas"]["Source"];
type Checklist = components["schemas"]["Checklist"];

export function contextPct(used: number | null | undefined, contextWindow: number): number | null {
  if (used === null || used === undefined || !(contextWindow > 0)) return null;
  return Math.max(0, Math.min(100, (used / contextWindow) * 100));
}

export function contextSignal(pct: number): "failed" | "warn" | null {
  return pct > 85 ? "failed" : pct >= 60 ? "warn" : null;
}

export function contextTone(pct: number): string {
  return pct > 85 ? "text-danger" : pct >= 60 ? "text-warn-fg" : "text-fg";
}

/**
 * How full the model's context window is, as a short bar — the same gauge the
 * account quotas use. Ink while there is room, amber past 60%, red past 85%.
 * Hidden until the session has made a request — a session that has never run
 * has no reading to show, which is not the same as zero.
 */
export function ContextRing({
  used,
  contextWindow,
}: {
  used: number | null | undefined;
  contextWindow: number;
}) {
  const { t } = useTranslation();
  const pct = contextPct(used, contextWindow);
  if (pct === null || used === null || used === undefined) return null;
  const rounded = Math.round(pct);
  const tone = contextTone(pct);
  const label = t("context: {{pct}}% used ({{used}}/{{window}})", {
    pct: rounded,
    used: formatInt(used),
    window: formatInt(contextWindow),
  });
  return (
    <span
      role="meter"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={rounded}
      data-signal={pct >= 60 ? "context" : undefined}
      className={cn("flex h-7 shrink-0 items-center gap-1 rounded-sm px-1.5", tone)}
      title={label}
    >
      <StackIcon aria-hidden="true" className={cn("size-3 shrink-0", pct < 60 && "text-faint")} />
      <span aria-hidden="true" className="relative h-1 w-6 shrink-0 bg-border">
        <span className="absolute inset-y-0 left-0 bg-current" style={{ width: `${pct}%` }} />
      </span>
      <span className="font-mono text-[10px] leading-none tabular-nums">{rounded}%</span>
    </span>
  );
}

function checklistGlyph(status: string): { mark: string; tone: string } {
  if (status === "completed") return { mark: "●", tone: "text-ok" };
  if (status === "in_progress") return { mark: "◐", tone: "text-warn-fg" };
  return { mark: "○", tone: "text-faint" };
}

/** Shared checklist query + loading state for both the desktop ChecklistChip and the tray top bar. */
export function useChecklistState(source: Source, id: string, toolTick: number): { data: Checklist | null; loading: boolean } {
  const api = useApi();
  const machine = useMachine();
  const { data, isLoading, refetch } = useQuery({
    enabled: source === "claude",
    queryKey: mq(machine, "checklist", source, id),
    queryFn: async () => {
      const res = await api.GET("/api/sessions/{source}/{id}/checklist", {
        params: { path: { source, id } },
      });
      // A session with no sidecar answers 404; that is "no checklist", not an
      // error worth retrying or surfacing.
      return res.data ?? null;
    },
    retry: false,
    staleTime: 10_000,
  });

  const fetchedAt = useRef(toolTick);
  useEffect(() => {
    if (toolTick === 0 || toolTick === fetchedAt.current) return;
    fetchedAt.current = toolTick;
    const timer = setTimeout(() => void refetch(), 2000);
    return () => clearTimeout(timer);
  }, [toolTick, refetch]);

  return { data: data && data.total > 0 ? data : null, loading: isLoading };
}

/** Shared checklist query for both the desktop ChecklistChip and the narrow tray summary popover. */
export function useChecklist(source: Source, id: string, toolTick: number): Checklist | null {
  return useChecklistState(source, id, toolTick).data;
}

/** Pure checklist items list, reusable inside any popover without nesting popovers. */
export function ChecklistItems({ items }: { items: Checklist["items"] }) {
  return (
    <div className="flex flex-col gap-1">
      {items.map((task) => {
        const { mark, tone } = checklistGlyph(task.status);
        return (
          <div key={task.id} className="flex items-start gap-1.5 font-mono text-2xs">
            <span
              data-signal={task.status === "completed" ? "ok" : task.status === "in_progress" ? "warn" : undefined}
              className={cn("shrink-0 leading-4", tone)}
              title={task.status}
            >
              {mark}
            </span>
            <span
              className={cn(
                "min-w-0 leading-4 break-words",
                task.status === "completed" ? "text-faint line-through" : "text-fg",
              )}
            >
              {task.title}
            </span>
          </div>
        );
      })}
    </div>
  );
}

/** Pure checklist chip view consuming lifted `useChecklist` data (avoids duplicate query/timers). */
export function ChecklistChipView({ data }: { data: Checklist }) {
  const { t } = useTranslation();
  return (
    <Popover>
      <PopoverTrigger
        title={t("task checklist")}
        aria-label={t("task checklist")}
        className="flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-sm px-1.5 font-mono text-2xs text-muted hover:bg-hover hover:text-fg"
      >
        <ListChecksIcon aria-hidden="true" className="size-3 shrink-0" />
        <span className="tabular-nums">
          {data.done}/{data.total}
        </span>
      </PopoverTrigger>
      <PopoverContent className="max-h-[50vh] w-72 max-w-[calc(100vw-2rem)] overflow-y-auto">
        <div className="mb-1 font-mono text-2xs text-faint">{t("task checklist")}</div>
        <ChecklistItems items={data.items} />
      </PopoverContent>
    </Popover>
  );
}

/**
 * `☑ done/total` for the task checklist Claude Code keeps beside a session,
 * with the list itself one tap away. Claude-only (codex has no such sidecar),
 * and absent until the session has actually planned something.
 */
export function ChecklistChip({
  source,
  id,
  toolTick,
}: {
  source: Source;
  id: string;
  toolTick: number;
}) {
  const data = useChecklist(source, id, toolTick);
  return data ? <ChecklistChipView data={data} /> : null;
}
