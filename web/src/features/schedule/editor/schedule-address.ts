/*
 * The form's own address: `/settings?section=scheduled tasks&schedule=…`, so
 * that back, a reload and a link each land on the same form.
 */

/** What the form is open on: nothing yet, a task to change, or a task to start a new one from. */
export type EditorTarget =
  | { kind: "new" }
  | { kind: "edit"; id: string }
  /** A second task beside the first. */
  | { kind: "copy"; id: string }
  /** A new task in place of one from before the options it lacks: that one goes off once this is saved. */
  | { kind: "replace"; id: string };

export const SCHEDULES_SECTION = "scheduled tasks";

const FROM = /^(copy|replace):(.+)$/;

/** The `schedule` of an address; null for the list. */
export function editorTarget(schedule: unknown): EditorTarget | null {
  if (typeof schedule !== "string" || schedule === "") return null;
  if (schedule === "new") return { kind: "new" };
  const from = FROM.exec(schedule);
  return from ? { kind: from[1] as "copy" | "replace", id: from[2]! } : { kind: "edit", id: schedule };
}

/** Whether an address of the settings is a form's: on a phone that fills the screen, with its own way back. */
export function showsForm({ section, schedule }: { section?: unknown; schedule?: unknown }): boolean {
  return section === SCHEDULES_SECTION && editorTarget(schedule) !== null;
}

export function editorSearch(target: EditorTarget): { section: string; schedule: string } {
  const schedule = target.kind === "new" ? "new" : target.kind === "edit" ? target.id : `${target.kind}:${target.id}`;
  return { section: SCHEDULES_SECTION, schedule };
}
