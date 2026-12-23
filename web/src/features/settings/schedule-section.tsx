/*
 * Settings › Scheduled tasks. Which of the two pages it is depends on the
 * device: one from before `/api/schedules` keeps the list and form it always
 * had, and every newer one gets the list with run records, or the form its
 * address names. Nothing of either is shown until the device has answered, so
 * the old page never flashes by.
 */
import { useSearch } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { useMachineNavigate } from "@/app/machine-route";
import { useSchedules } from "@/features/schedule/approval-model";
import { ScheduleEditorPage } from "@/features/schedule/editor/editor-page";
import { editorTarget, SCHEDULES_SECTION } from "@/features/schedule/editor/schedule-address";
import { SchedulesPage, type ListPlace } from "@/features/schedule/schedules-page";
import { useMachine } from "@/lib/machines/context";
import { LegacyScheduleSection } from "./legacy-schedule-section";

export function ScheduleSection() {
  const machine = useMachine();
  const navigate = useMachineNavigate();
  const query = useSchedules();
  const { schedule } = useSearch({ strict: false }) as { schedule?: string };
  const target = editorTarget(schedule);
  // Where the list was left for the form, on this device; leaving the page forgets it.
  const place = useRef<{ machine: string; place: ListPlace } | null>(null);
  const old = query.data?.status === "unsupported";
  // The older page has its form in the list, and none of its own: the address says so too.
  useEffect(() => {
    if (old && schedule !== undefined) void navigate({ to: "/settings", search: { section: SCHEDULES_SECTION }, replace: true });
  }, [navigate, old, schedule]);
  // Another device is another page: a form filled in for this one is not saved to that one.
  if (old) return <LegacyScheduleSection key={machine} />;
  if (target) {
    return (
      <ScheduleEditorPage
        key={`${machine} ${schedule}`}
        target={target}
        result={query.data}
        retrying={query.isFetching}
        refetch={async () => (await query.refetch()).data}
      />
    );
  }
  return (
    <SchedulesPage
      key={machine}
      result={query.data}
      onRetry={() => void query.refetch()}
      retrying={query.isFetching}
      initialPlace={place.current?.machine === machine ? place.current.place : null}
      onLeft={(left) => {
        place.current = { machine, place: left };
      }}
    />
  );
}
