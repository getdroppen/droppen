/**
 * Plugin panes in layouts.
 *
 * A pane that shows plugin content is `{kind: "plugin", plugin, pane, state?, machine?}`.
 * Layouts saved before plugins existed hold `{kind: "tasks"}`; that is read as
 * the tasks plugin's checklist pane, forever. The checklist is also *saved* in
 * the old form when on the home machine with empty state, so a layout saved now
 * still means something to a previous binary (whose sanitizer turns unknown
 * kinds into an empty picker).
 */
import type { PaneState } from "@droppen/plugin-sdk";
import type { MachineKey } from "@/lib/machines/key";
import { PLUGIN_PAGE_PANE_ID } from "./frame/protocol";

export { PLUGIN_PAGE_PANE_ID };

export interface PluginPaneContent {
  kind: "plugin";
  plugin: string;
  pane: string;
  state?: PaneState;
  machine?: MachineKey;
}

/** Old layout kinds and the plugin pane each one now is. */
const LEGACY: Record<string, { plugin: string; pane: string }> = {
  tasks: { plugin: "tasks", pane: "checklist" },
};

/** Content as the pane renders it: a legacy kind becomes its plugin pane. */
export function readPaneContent<C extends { kind: string }>(content: C): C | PluginPaneContent {
  const legacy = LEGACY[content.kind];
  return legacy ? { kind: "plugin", ...legacy } : content;
}

/** Content as the layout stores it. */
export function storePaneContent(content: PluginPaneContent): PluginPaneContent {
  return content;
}

/** A pane state the server will keep: flat, primitive values, ≤ 2 KB as JSON. */
export function validPaneState(state: unknown): state is PaneState {
  if (!state || typeof state !== "object" || Array.isArray(state)) return false;
  const flat = Object.values(state).every((v) => v === null || ["string", "number", "boolean"].includes(typeof v));
  return flat && JSON.stringify(state).length <= 2048;
}
