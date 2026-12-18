import { useEffect, useSyncExternalStore } from "react";
import { parseSvgGlyph, type Glyph } from "@/components/glyph";
import { useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { useAcpAgents, type AcpAgentList } from "./acp-agent";

type IconLoader = () => Promise<string>;

const ICON_SLUG = /^([a-z0-9][a-z0-9-]*)\.svg$/;

function iconIdFromPath(path: string): string | null {
  return ICON_SLUG.exec(path.slice(path.lastIndexOf("/") + 1))?.[1] ?? null;
}

/**
 * Small vector marks (`agy`, `opencode` — <500 B each) are inlined eagerly so
 * they never flash the generic icon or trigger tiny extra chunk requests.
 * Larger traced SVGs (e.g. `bub.svg`, ~13 KB) load on demand when an agent
 * using that mark is shown. Outside Vite (unit tests running sources directly)
 * there is no glob helper, so none are wired.
 */
function eagerBundledGlyphs(): Map<string, Glyph> {
  let raw: Record<string, string>;
  try {
    raw = import.meta.glob<string>(["./presets/icons/agy.svg", "./presets/icons/opencode.svg"], {
      query: "?raw",
      import: "default",
      eager: true,
    });
  } catch {
    return new Map();
  }
  return glyphsById(raw);
}

function bundledIconLoaders(eagerIds: ReadonlySet<string>): Map<string, IconLoader> {
  const loaders = new Map<string, IconLoader>();
  let raw: Record<string, IconLoader>;
  try {
    raw = import.meta.glob<string>(
      ["./presets/icons/*.svg", "!./presets/icons/agy.svg", "!./presets/icons/opencode.svg"],
      { query: "?raw", import: "default" },
    );
  } catch {
    return loaders;
  }
  for (const [path, load] of Object.entries(raw)) {
    const id = iconIdFromPath(path);
    if (id && !eagerIds.has(id)) loaders.set(id, load);
  }
  return loaders;
}

/** The marks in `files` (path → SVG text), by the agent id each file is named for. */
export function glyphsById(files: Record<string, string>): Map<string, Glyph> {
  const glyphs = new Map<string, Glyph>();
  for (const [path, svg] of Object.entries(files)) {
    const id = iconIdFromPath(path);
    const glyph = id ? parseSvgGlyph(`acp-agent:${id}`, svg) : null;
    if (id && glyph) glyphs.set(id, glyph);
  }
  return glyphs;
}

let loadedGlyphs: ReadonlyMap<string, Glyph> = eagerBundledGlyphs();
const ICON_LOADERS = bundledIconLoaders(new Set(loadedGlyphs.keys()));
const inflight = new Set<string>();
const listeners = new Set<() => void>();

function subscribeGlyphs(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function getGlyphSnapshot(): ReadonlyMap<string, Glyph> {
  return loadedGlyphs;
}

/** Request the bundled SVG mark for `id` on demand; no-op when already loaded or absent. */
export function requestAcpAgentGlyph(id: string | null | undefined): void {
  if (!id || loadedGlyphs.has(id) || inflight.has(id)) return;
  const load = ICON_LOADERS.get(id);
  if (!load) return;
  inflight.add(id);
  void load()
    .then((svg) => {
      const glyph = parseSvgGlyph(`acp-agent:${id}`, svg);
      if (!glyph) return;
      const next = new Map(loadedGlyphs);
      next.set(id, glyph);
      loadedGlyphs = next;
      for (const listener of listeners) listener();
    })
    .catch(() => {
      inflight.delete(id);
    });
}

/** Subscribe to loaded ACP agent marks and request marks for `ids` on demand. */
export function useAcpAgentGlyphs(ids?: readonly (string | null | undefined)[]): ReadonlyMap<string, Glyph> {
  const glyphs = useSyncExternalStore(subscribeGlyphs, getGlyphSnapshot, getGlyphSnapshot);
  const key = ids?.filter(Boolean).join("\0") ?? "";
  useEffect(() => {
    if (!key) return;
    for (const id of key.split("\0")) requestAcpAgentGlyph(id);
  }, [key]);
  return glyphs;
}

/** The generic mark of an ACP agent: a terminal prompt, for any agent without one of its own. */
export const ACP_GLYPH: Glyph = {
  id: "acp",
  viewBox: "0 0 24 24",
  paths: ["M4 4h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2Zm0 2v12h16V6ZM6.3 9.4 7.7 8l4 4-4 4-1.4-1.4 2.6-2.6ZM12 14.5h5.5v1.8H12Z"],
};

/** The mark of the agent `id`: `presets/icons/<id>.svg`, or the generic one. */
export function acpAgentGlyph(id: string | null | undefined, glyphs: ReadonlyMap<string, Glyph> = loadedGlyphs): Glyph {
  return (id && glyphs.get(id)) || ACP_GLYPH;
}

/** Reactive mark of a single ACP agent `id`, loading its SVG chunk on demand. */
export function useAcpAgentGlyph(id: string | null | undefined): Glyph {
  const glyphs = useAcpAgentGlyphs(id ? [id] : undefined);
  return acpAgentGlyph(id, glyphs);
}

/** How one ACP agent is shown wherever a session or a picker names it. */
export interface AcpAgentLook {
  /** Its name: as configured, else its built-in's, else its id; `null` for no agent at all. */
  name: string | null;
  glyph: Glyph;
  /** The agent is not configured (any more): its sessions are shown, not continued. */
  removed: boolean;
}

/**
 * The look of the agent `id` given what the device lists. While the list is
 * still loading nothing is called removed.
 */
export function acpAgentLook(id: string | null | undefined, list: AcpAgentList | undefined, glyphs?: ReadonlyMap<string, Glyph>): AcpAgentLook {
  const glyph = acpAgentGlyph(id, glyphs);
  if (!id) return { name: null, glyph, removed: false };
  const configured = list?.agents.find((agent) => agent.id === id);
  if (configured) return { name: configured.name, glyph, removed: false };
  const preset = list?.presets.find((candidate) => candidate.id === id);
  return { name: preset?.name ?? id, glyph, removed: list !== undefined };
}

/**
 * {@link acpAgentLook} for the agents of the device in view. A session of
 * another device's (`machine`, in a list of several) is not looked up: it is
 * drawn with its agent's mark and named by its agent's id.
 */
export function useAcpAgentLook(id: string | null | undefined, machine?: MachineKey): AcpAgentLook {
  const here = useMachine();
  const ours = machine === undefined || machine === here;
  const { data } = useAcpAgents(ours && !!id);
  const glyphs = useAcpAgentGlyphs(id ? [id] : undefined);
  return acpAgentLook(id, ours ? data : undefined, glyphs);
}

/**
 * What the device's list says of an ACP session's agent, for doing anything on
 * its behalf (a permission decided): there, or removed, or not known for
 * certain — the list is on its way or being read again (one read a while ago
 * may predate the agent's removal), its reading waits for the browser to be
 * online again, it failed to come, or the session does not name its agent at
 * all. Only `configured` lets a decision go: an old list's word is not taken
 * for it.
 */
export type AcpAgentPresence =
  | { state: "configured" | "removed" }
  | { state: "unknown"; why: "checking" | "failed" | "unnamed" };

/** {@link AcpAgentPresence} from the state of the device's list. */
export function acpAgentPresence(
  id: string | null | undefined,
  list: { data: AcpAgentList | undefined; isFetching: boolean; isError: boolean; isPaused?: boolean },
): AcpAgentPresence {
  if (!id) return { state: "unknown", why: "unnamed" };
  if (list.isFetching || list.isPaused || (!list.data && !list.isError)) return { state: "unknown", why: "checking" };
  if (list.isError || !list.data) return { state: "unknown", why: "failed" };
  return { state: list.data.agents.some((agent) => agent.id === id) ? "configured" : "removed" };
}

/**
 * {@link acpAgentPresence} for an ACP session (`acp`) of the device in view,
 * with `retry` to read the list again once it failed, and `gone` when the
 * last list read leaves the agent out (as {@link acpAgentLook} draws it),
 * whether that list is being read again or failed to be; `null` for any
 * other session, which has no agent to wait for.
 */
export function useAcpAgentPresence(acp: boolean, id: string | null | undefined): (AcpAgentPresence & { retry?: () => void; gone: boolean }) | null {
  const { data, isFetching, isError, isPaused, refetch } = useAcpAgents(acp && !!id);
  if (!acp) return null;
  const presence = acpAgentPresence(id, { data, isFetching, isError, isPaused });
  const gone = acpAgentLook(id, data).removed;
  return presence.state === "unknown" && presence.why === "failed" ? { ...presence, gone, retry: () => void refetch() } : { ...presence, gone };
}
