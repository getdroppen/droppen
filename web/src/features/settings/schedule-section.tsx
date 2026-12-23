/*
 * Settings › Scheduled tasks. Which of the two pages it is depends on the
 * device: one from before `/api/schedules` keeps the list and form it always
 * had, and every newer one gets the list with run records. Nothing of either
 * is shown until the device has answered, so the old page never flashes by.
 */
import { useSchedules } from "@/features/schedule/approval-model";
import { SchedulesPage } from "@/features/schedule/schedules-page";
import { useMachine } from "@/lib/machines/context";
import { LegacyScheduleSection } from "./legacy-schedule-section";

export function ScheduleSection() {
  const machine = useMachine();
  const query = useSchedules();
  // Another device is another page: a form filled in for this one is not saved to that one.
  if (query.data?.status === "unsupported") return <LegacyScheduleSection key={machine} />;
  return <SchedulesPage key={machine} result={query.data} onRetry={() => void query.refetch()} retrying={query.isFetching} />;
}
