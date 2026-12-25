import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useRouter, useRouterState } from "@tanstack/react-router";
import type { TFunction } from "i18next";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import type { components } from "@/api/schema";
import { useFeedConnected, useGlobalFeedStore } from "./global-feed";
import { namesMachines, paneTreeApi, reducePaneTree, type PaneTreeApi, type PaneTreeState } from "./pane-tree";
import {
  applyLocalEdit,
  classifySave,
  dropScreen,
  EMPTY_COPY,
  hasPendingEdit,
  isRetrying,
  isUnsaved,
  metadataLanded,
  needsRefetch,
  reconcileScreens,
  resolveConflict,
  retryDelay,
  saveError,
  seedScreen,
  withSync,
  type ScreensWorkingCopy,
  type SentLayout,
} from "./screen-sync";
import { authHeader } from "@/lib/auth";
import { useUnsavedState } from "@/lib/unsaved-state";
import { useApi, useMachine, useMachineRuntime } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { acquireMachineLive, MachineLiveError } from "@/lib/machines/live";
import { mq } from "@/lib/machines/query";
import { transportFor } from "@/lib/machines/registry";

export type ScreenActionKind = "create" | "update" | "delete";

/** Turn a screen mutation or main-device connection failure into a clear localized message. */
export function screenActionErrorText(action: ScreenActionKind, err: unknown, t: TFunction): string {
  if (err instanceof MachineLiveError) {
    switch (err.kind) {
      case "offline":
        return t("{{name}} keeps your screens and cannot be reached right now. Try again once it is online.", {
          name: err.machineName,
        });
      case "timeout":
        if (err.online) {
          return t("{{name}} keeps your screens and is online, but could not be reached right now. Try again.", {
            name: err.machineName,
          });
        }
        return t("{{name}} keeps your screens and cannot be reached right now. Try again once it is online.", {
          name: err.machineName,
        });
      case "refused":
        if (err.canManage) {
          return t("{{name}} keeps your screens and does not accept changes from this device.", {
            name: err.machineName,
          });
        }
        return t(
          "{{name}} keeps your screens and does not accept changes from this device. On another of your devices, open my devices and make this device a full device, then try again.",
          { name: err.machineName },
        );
      case "stale":
        return t(
          "{{name}} keeps your screens and is waiting for this device to be confirmed. Open Droppen once on another device of the account, then try again.",
          { name: err.machineName },
        );
    }
  }
  const message = errorText(err);
  if (action === "create") return t("The screen could not be made: {{message}}", { message });
  if (action === "delete") return t("The screen could not be deleted: {{message}}", { message });
  return t("The screen could not be updated: {{message}}", { message });
}

function isAbortError(err: unknown): boolean {
  return err instanceof DOMException && err.name === "AbortError";
}

export type ScreenInfo = components["schemas"]["Screen"];
type ScreenList = components["schemas"]["ScreenList"];

/** The screens are the home machine's (`lib/machines/registry.ts`), and so is their cache entry. */
const screensKey = (machine: MachineKey) => mq(machine, "screens");

export interface ScreensApi {
  screens: ScreenInfo[] | undefined;
  activeScreenId: string | null;
  /** Null until the screen's layout has been seeded from the server list. */
  treeApiFor: (id: string) => PaneTreeApi | null;
  /** Whether the screen's last layout change has not reached the server: retrying, or refused. */
  isScreenUnsaved: (id: string) => boolean;
  /** Why the server refused the screen's last layout change, when it will not be retried. */
  screenSaveError: (id: string) => string | null;
  /** When the screen was last replaced by another device's newer copy, while it showed. */
  conflictNoticeAt: (id: string) => number | null;
  dismissConflictNotice: (id: string) => void;
  /**
   * Whether the device keeping the screen dropped its panes' other devices on
   * the last save: a build from before panes named their device
   * (`crates/droppen-server/src/screens`), which kept only what it knew.
   */
  machinesDropped: (id: string) => boolean;
  dismissMachinesDropped: (id: string) => void;
  createScreen: () => Promise<boolean>;
  creating: boolean;
  renameScreen: (id: string, title: string) => Promise<void>;
  setScreenEmoji: (id: string, emoji: string) => Promise<void>;
  removeScreen: (id: string) => Promise<boolean>;
  isRemovingScreen: (id: string) => boolean;
  actionError: string | null;
  dismissActionError: () => void;
}

interface ScreenActionsApi {
  dismissConflictNotice: (id: string) => void;
  dismissMachinesDropped: (id: string) => void;
  createScreen: () => Promise<boolean>;
  creating: boolean;
  renameScreen: (id: string, title: string) => Promise<void>;
  setScreenEmoji: (id: string, emoji: string) => Promise<void>;
  removeScreen: (id: string) => Promise<boolean>;
  isRemovingScreen: (id: string) => boolean;
  actionError: string | null;
  dismissActionError: () => void;
  /** Latest active screen's tree API (read on demand by hotkeys without subscribing to drag updates). */
  getActiveTreeApi: () => PaneTreeApi | null;
}

/** Provided by `ScreensProvider`; the ui-audit fixture provides a still one of its own. */
export const ScreensContext = createContext<ScreensApi | null>(null);
const ScreensActionsContext = createContext<ScreenActionsApi | null>(null);

export function useScreens(): ScreensApi {
  const apiValue = useContext(ScreensContext);
  if (!apiValue) throw new Error("useScreens outside ScreensProvider");
  return apiValue;
}

/** Stable screen actions that do not re-render consumers when split layouts change. */
export function useScreenActions(): ScreenActionsApi {
  const actions = useContext(ScreensActionsContext);
  if (!actions) throw new Error("useScreenActions outside ScreensProvider");
  return actions;
}

const PERSIST_DELAY_MS = 600;
/** How long the "changed on another device" notice stays up on its own. */
const NOTICE_MS = 8_000;

/**
 * Screens are persistent pane layouts stored server-side, and may be open on
 * several devices at once. Each browser keeps a working copy of every layout:
 * edits apply locally first and are debounced into PATCHes that name the
 * revision they were made against, so a save based on a layout another device
 * has since replaced is refused rather than written over it. The rules — when
 * a newer server copy is adopted, what a refusal does, how a failed save is
 * retried — live in `screen-sync.ts`; this provider holds the state and does
 * the I/O.
 *
 * The list refreshes when the global feed says a screen changed, and on a
 * 15-second poll as the fallback for a feed that is down.
 */
export function ScreensProvider({ children }: { children: React.ReactNode }) {
  const { t } = useTranslation();
  const tRef = useRef(t);
  tRef.current = t;
  const machine = useMachine();
  const runtime = useMachineRuntime();
  const api = useApi();
  const router = useRouter();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const feed = useGlobalFeedStore();
  const feedConnected = useFeedConnected();
  const unmountRef = useRef<AbortController | null>(null);
  if (!unmountRef.current) unmountRef.current = new AbortController();
  useEffect(() => {
    const controller = new AbortController();
    unmountRef.current = controller;
    return () => controller.abort();
  }, []);
  const activeScreenId = useRouterState({
    select: (s) => /^\/screens\/([\w-]+)/.exec(s.location.pathname)?.[1] ?? null,
  });
  const activeScreenIdRef = useRef(activeScreenId);
  activeScreenIdRef.current = activeScreenId;

  const { data: list } = useQuery({
    queryKey: screensKey(machine),
    queryFn: async ({ signal }) => {
      const res = await api.GET("/api/screens", { signal });
      // Thrown rather than read as an empty list: an empty list would close
      // every open screen, and a failed fetch keeps the last good one instead.
      if (!res.data) throw new Error("failed to list screens");
      return res.data;
    },
    // The fallback: the feed pushes screen updates while live, so poll only when disconnected.
    refetchInterval: feedConnected ? false : 15_000,
  });

  /**
   * The working copy, mirrored in a ref so that the save machinery — timers
   * and requests that outlive any one render — always reads the newest value.
   */
  const copyRef = useRef<ScreensWorkingCopy>(EMPTY_COPY);
  const [copy, setCopy] = useState<ScreensWorkingCopy>(EMPTY_COPY);
  const commit = useCallback((next: ScreensWorkingCopy) => {
    if (next === copyRef.current) return;
    copyRef.current = next;
    setCopy(next);
  }, []);

  const [notices, setNotices] = useState<Record<string, number>>({});
  const raiseNotice = useCallback((id: string) => {
    const at = Date.now();
    setNotices((prev) => ({ ...prev, [id]: at }));
    setTimeout(() => {
      setNotices((prev) => {
        if (prev[id] !== at) return prev;
        const next = { ...prev };
        delete next[id];
        return next;
      });
    }, NOTICE_MS);
  }, []);
  const dismissConflictNotice = useCallback((id: string) => {
    setNotices((prev) => {
      if (!(id in prev)) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    });
  }, []);

  const [dropped, setDropped] = useState<Record<string, true>>({});
  const noteDropped = useCallback((id: string) => setDropped((prev) => (prev[id] ? prev : { ...prev, [id]: true })), []);
  const dismissMachinesDropped = useCallback((id: string) => {
    setDropped((prev) => {
      if (!(id in prev)) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    });
  }, []);
  const machinesDropped = useCallback((id: string) => dropped[id] === true, [dropped]);

  /** The newest list revision seen, so a slow response cannot roll the list back. */
  const listRevisionRef = useRef(0);
  useEffect(() => {
    if (!list || list.listRevision < listRevisionRef.current) return;
    listRevisionRef.current = list.listRevision;
    commit(reconcileScreens(copyRef.current, list.screens));
  }, [list, commit]);

  /** One server screen into the cached list, unless the list already holds a newer one. */
  const putInCache = useCallback(
    (screen: ScreenInfo) => {
      queryClient.setQueryData<ScreenList>(screensKey(machine), (old) =>
        old
          ? { ...old, screens: old.screens.map((s) => (s.id === screen.id && screen.revision >= s.revision ? screen : s)) }
          : old,
      );
    },
    [queryClient, machine],
  );

  const engine = useMemo(() => {
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const chains = new Map<string, Promise<unknown>>();

    /** Writes to one screen go one at a time, each reading the revision the last one left. */
    function enqueue<T>(id: string, task: () => Promise<T>): Promise<T> {
      const run = (chains.get(id) ?? Promise.resolve()).then(task);
      chains.set(id, run.catch(() => undefined));
      return run;
    }

    function schedule(id: string, delay: number) {
      const timer = timers.get(id);
      if (timer) clearTimeout(timer);
      timers.set(
        id,
        setTimeout(() => {
          timers.delete(id);
          void enqueue(id, () => saveLayout(id));
        }, delay),
      );
    }

    function forget(id: string) {
      const timer = timers.get(id);
      if (timer) clearTimeout(timer);
      timers.delete(id);
      commit(dropScreen(copyRef.current, id));
    }

    /** Send the working tree, based on the revision it was edited against. */
    async function saveLayout(id: string): Promise<void> {
      const before = copyRef.current;
      const sync = before.syncs[id];
      const tree = before.trees[id];
      if (!sync || !tree || !hasPendingEdit(sync)) return;
      const sent: SentLayout = { seq: sync.editSeq, layout: tree.root };
      let status: number | undefined;
      let body: unknown;
      try {
        const res = await api.PATCH("/api/screens/{id}", {
          params: { path: { id } },
          body: { layout: tree.root, baseRevision: sync.revision },
        });
        status = res.response.status;
        body = res.data ?? res.error;
      } catch {
        status = undefined;
      }
      if (!copyRef.current.syncs[id]) return; // deleted while the save was out
      switch (classifySave(status)) {
        case "saved": {
          const screen = body as ScreenInfo;
          // Sent with panes on other devices, saved without: an older build keeps the screen.
          if (namesMachines(sent.layout) && !namesMachines(screen.layout)) noteDropped(id);
          commit(withSync(copyRef.current, id, { type: "saved", revision: screen.revision, seq: sent.seq, layout: screen.layout }));
          putInCache(screen);
          break;
        }
        case "conflict": {
          const screen = (body as components["schemas"]["ScreenConflict"]).screen;
          const resolved = resolveConflict(copyRef.current, screen, sent);
          commit(resolved.copy);
          putInCache(screen);
          if (resolved.notice) raiseNotice(id);
          break;
        }
        case "gone":
          forget(id);
          void queryClient.invalidateQueries({ queryKey: screensKey(machine) });
          return;
        case "retry":
          commit(withSync(copyRef.current, id, { type: "failed", sent }));
          schedule(id, retryDelay(copyRef.current.syncs[id]?.failures ?? 1));
          return;
        case "rejected": {
          const error = (body as { error?: string } | undefined)?.error;
          commit(withSync(copyRef.current, id, { type: "rejected", error: error || `HTTP ${status}` }));
          return;
        }
      }
      // Edits made while this save was out — or kept through a 409 that turned
      // out to be our own lost save, or a rename — go next, on the new base.
      const after = copyRef.current.syncs[id];
      if (after && hasPendingEdit(after)) schedule(id, PERSIST_DELAY_MS);
    }

    /** A layout edit was made: save it after the debounce, unless a retry is already waiting. */
    function edited(id: string) {
      if (isRetrying(copyRef.current.syncs[id]) && timers.has(id)) return;
      schedule(id, PERSIST_DELAY_MS);
    }

    /** Retry every failed save now — the feed just came back, so the server likely did too. */
    function retryFailedNow() {
      for (const [id, sync] of Object.entries(copyRef.current.syncs)) {
        if (isRetrying(sync)) schedule(id, 0);
      }
    }

    /**
     * A rename or icon change. It goes through the same queue as the layout
     * saves, so it never races one. A refusal is resolved like a save's, and
     * then the change is sent once more on top of the server's screen — unless
     * the server already shows it (its answer was lost and it landed anyway).
     */
    function writeMetadata(id: string, patch: { title?: string; emoji?: string }): Promise<void> {
      return enqueue(id, async () => {
        let release: (() => void) | null = null;
        try {
          release = await acquireMachineLive(runtime, { signal: unmountRef.current?.signal });
          for (let attempt = 0; ; attempt++) {
            const res = await api.PATCH("/api/screens/{id}", {
              params: { path: { id } },
              body: { ...patch, baseRevision: copyRef.current.syncs[id]?.revision ?? 1 },
            });
            if (res.data) {
              commit(withSync(copyRef.current, id, { type: "rebased", revision: res.data.revision, layout: res.data.layout }));
              putInCache(res.data);
              return;
            }
            const error = res.error as { error?: string; screen?: ScreenInfo } | undefined;
            if (res.response.status === 409 && error?.screen && attempt === 0) {
              const resolved = resolveConflict(copyRef.current, error.screen);
              commit(resolved.copy);
              putInCache(error.screen);
              if (resolved.notice) raiseNotice(id);
              const after = copyRef.current.syncs[id];
              if (after && hasPendingEdit(after) && !timers.has(id)) schedule(id, PERSIST_DELAY_MS);
              if (metadataLanded(error.screen, patch)) return;
              continue;
            }
            const status = res.response.status;
            throw new ApiError(res.error ?? { error: `HTTP ${status}` });
          }
        } finally {
          release?.();
        }
      });
    }

    /**
     * The page is going away with edits still waiting: send them with
     * `keepalive`, still based on the revision they were made against, so a
     * stale one is refused rather than written over another device's layout.
     *
     * Nothing is marked saved and no timer is cleared, because nothing will
     * hear the answer: a page that really unloads takes its timers with it,
     * and one restored from the back-forward cache resumes them and saves
     * again — a `409` against its own keepalive save, which
     * `resolveConflict` recognises as landed and tells nobody.
     */
    function flushOnPageHide() {
      const { trees, syncs } = copyRef.current;
      for (const [id, sync] of Object.entries(syncs)) {
        const tree = trees[id];
        if (!tree || !hasPendingEdit(sync)) continue;
        // Through the machine's transport, so in cloud mode it reaches the machine.
        const request = new Request(`/api/screens/${id}`, {
          method: "PATCH",
          // Raw fetch, so the token the api client injects has to go on by hand.
          headers: { "Content-Type": "application/json", ...authHeader() },
          body: JSON.stringify({ layout: tree.root, baseRevision: sync.revision }),
          keepalive: true,
        });
        void transportFor(machine)
          .fetch(request)
          .catch(() => undefined);
        // Remembered, so that if this page lives on and its next save is
        // refused by this one, that refusal reads as the save it is.
        commit(withSync(copyRef.current, id, { type: "unanswered", sent: { seq: sync.editSeq, layout: tree.root } }));
      }
    }

    return { edited, retryFailedNow, writeMetadata, flushOnPageHide, forget };
  }, [api, machine, runtime, commit, putInCache, queryClient, raiseNotice, noteDropped]);

  useEffect(() => {
    window.addEventListener("pagehide", engine.flushOnPageHide);
    return () => window.removeEventListener("pagehide", engine.flushOnPageHide);
  }, [engine]);

  // Another device (or another tab) changed something: look again.
  useEffect(
    () =>
      feed.onScreens((event) => {
        if (event.type === "screens:resync") engine.retryFailedNow();
        const known = Math.max(listRevisionRef.current, queryClient.getQueryData<ScreenList>(screensKey(machine))?.listRevision ?? 0);
        if (needsRefetch(event, known || undefined, (id) => copyRef.current.syncs[id]?.revision)) {
          void queryClient.invalidateQueries({ queryKey: screensKey(machine) });
        }
      }),
    [feed, queryClient, engine, machine],
  );

  const updateTree = useCallback(
    (id: string, fn: (state: PaneTreeState) => PaneTreeState) => {
      const { copy: next, edited } = applyLocalEdit(copyRef.current, id, fn);
      commit(next);
      if (edited) engine.edited(id);
    },
    [commit, engine],
  );

  // Cache one PaneTreeApi per (screen id, PaneTreeState, updateTree) so editing
  // screen A keeps screen B's API identity intact and avoids re-rendering hidden screens.
  const apiCacheRef = useRef(new Map<string, { state: PaneTreeState; updateTree: typeof updateTree; api: PaneTreeApi }>());
  useEffect(() => {
    for (const id of apiCacheRef.current.keys()) {
      if (!(id in copy.trees)) apiCacheRef.current.delete(id);
    }
  }, [copy.trees]);
  const cachedTreeApi = useCallback(
    (id: string, state: PaneTreeState | undefined): PaneTreeApi | null => {
      if (!state) return null;
      const hit = apiCacheRef.current.get(id);
      if (hit && hit.state === state && hit.updateTree === updateTree) return hit.api;
      const next = paneTreeApi(state, (action) => updateTree(id, (s) => reducePaneTree(s, action)));
      apiCacheRef.current.set(id, { state, updateTree, api: next });
      return next;
    },
    [updateTree],
  );

  const treeApiFor = useCallback(
    (id: string): PaneTreeApi | null => cachedTreeApi(id, copy.trees[id]),
    [copy.trees, cachedTreeApi],
  );

  const getActiveTreeApi = useCallback((): PaneTreeApi | null => {
    const id = activeScreenIdRef.current;
    return id ? cachedTreeApi(id, copyRef.current.trees[id]) : null;
  }, [cachedTreeApi]);

  const isScreenUnsaved = useCallback((id: string) => isUnsaved(copy.syncs[id]), [copy.syncs]);
  const hasUnsavedScreenLayout = useMemo(
    () => Object.values(copy.syncs).some((sync) => hasPendingEdit(sync) || isUnsaved(sync)),
    [copy.syncs],
  );
  useUnsavedState("screen-layout-unsaved", hasUnsavedScreenLayout);
  const screenSaveError = useCallback((id: string) => saveError(copy.syncs[id]), [copy.syncs]);
  const conflictNoticeAt = useCallback((id: string) => notices[id] ?? null, [notices]);

  const [actionError, setActionError] = useState<string | null>(null);
  const dismissActionError = useCallback(() => setActionError(null), []);
  const [removingIds, setRemovingIds] = useState<ReadonlySet<string>>(() => new Set());
  const removingRef = useRef<Set<string>>(new Set());

  const create = useMutation({
    mutationFn: async (startedAt: string) => {
      const release = await acquireMachineLive(runtime, { signal: unmountRef.current?.signal });
      try {
        const res = await api.POST("/api/screens", { body: {} });
        if (!res.data) {
          const status = res.response.status;
          throw new ApiError(res.error ?? { error: `HTTP ${status}` });
        }
        return { screen: res.data, startedAt };
      } finally {
        release();
      }
    },
    onSuccess: ({ screen, startedAt }) => {
      setActionError(null);
      // Write-through so the rail entry and layout exist before the refetch.
      queryClient.setQueryData<ScreenList>(screensKey(machine), (old) => ({
        listRevision: old?.listRevision ?? 0,
        screens: [...(old?.screens ?? []).filter((s) => s.id !== screen.id), screen],
      }));
      commit(seedScreen(copyRef.current, screen));
      void queryClient.invalidateQueries({ queryKey: screensKey(machine) });
      if (router.state.location.href === startedAt) {
        void navigate({ to: "/screens/$id", params: { id: screen.id } });
      }
    },
    onError: (err) => {
      if (!isAbortError(err)) setActionError(screenActionErrorText("create", err, tRef.current));
    },
  });

  const remove = useMutation({
    mutationFn: async (id: string) => {
      const release = await acquireMachineLive(runtime, { signal: unmountRef.current?.signal });
      try {
        const res = await api.DELETE("/api/screens/{id}", { params: { path: { id } } });
        // Already gone is what was asked for.
        if (res.error && res.response.status !== 404) {
          throw new ApiError(res.error);
        }
        return id;
      } finally {
        release();
      }
    },
    onSuccess: (id) => {
      setActionError(null);
      queryClient.setQueryData<ScreenList>(screensKey(machine), (old) =>
        old ? { ...old, screens: old.screens.filter((s) => s.id !== id) } : old,
      );
      engine.forget(id);
      void queryClient.invalidateQueries({ queryKey: screensKey(machine) });
      if (activeScreenIdRef.current === id) void navigate({ to: "/sessions" });
    },
    onError: (err) => {
      if (!isAbortError(err)) setActionError(screenActionErrorText("delete", err, tRef.current));
    },
  });

  const createPendingRef = useRef(false);
  const createMutateAsync = create.mutateAsync;
  const removeMutateAsync = remove.mutateAsync;
  const createScreen = useCallback(async (): Promise<boolean> => {
    if (createPendingRef.current) return false;
    createPendingRef.current = true;
    setActionError(null);
    const startedAt = router.state.location.href;
    try {
      await createMutateAsync(startedAt);
      return true;
    } catch {
      return false;
    } finally {
      createPendingRef.current = false;
    }
  }, [createMutateAsync, router]);
  const translateMetadataError = useCallback((err: unknown): never => {
    if (isAbortError(err)) throw err;
    throw new Error(screenActionErrorText("update", err, tRef.current));
  }, []);
  const renameScreen = useCallback(
    (id: string, title: string) => engine.writeMetadata(id, { title }).catch(translateMetadataError),
    [engine, translateMetadataError],
  );
  const setScreenEmoji = useCallback(
    (id: string, emoji: string) => engine.writeMetadata(id, { emoji }).catch(translateMetadataError),
    [engine, translateMetadataError],
  );
  const removeScreen = useCallback(
    async (id: string): Promise<boolean> => {
      if (removingRef.current.has(id)) return false;
      removingRef.current.add(id);
      setRemovingIds(new Set(removingRef.current));
      setActionError(null);
      try {
        await removeMutateAsync(id);
        return true;
      } catch {
        return false;
      } finally {
        removingRef.current.delete(id);
        setRemovingIds(new Set(removingRef.current));
      }
    },
    [removeMutateAsync],
  );
  const isRemovingScreen = useCallback((id: string) => removingIds.has(id), [removingIds]);

  const screens = list?.screens;
  const value = useMemo<ScreensApi>(
    () => ({
      screens,
      activeScreenId,
      treeApiFor,
      isScreenUnsaved,
      screenSaveError,
      conflictNoticeAt,
      dismissConflictNotice,
      machinesDropped,
      dismissMachinesDropped,
      createScreen,
      creating: create.isPending,
      renameScreen,
      setScreenEmoji,
      removeScreen,
      isRemovingScreen,
      actionError,
      dismissActionError,
    }),
    [
      screens,
      activeScreenId,
      treeApiFor,
      isScreenUnsaved,
      screenSaveError,
      conflictNoticeAt,
      dismissConflictNotice,
      machinesDropped,
      dismissMachinesDropped,
      createScreen,
      create.isPending,
      renameScreen,
      setScreenEmoji,
      removeScreen,
      isRemovingScreen,
      actionError,
      dismissActionError,
    ],
  );

  const actions = useMemo<ScreenActionsApi>(
    () => ({
      dismissConflictNotice,
      dismissMachinesDropped,
      createScreen,
      creating: create.isPending,
      renameScreen,
      setScreenEmoji,
      removeScreen,
      isRemovingScreen,
      actionError,
      dismissActionError,
      getActiveTreeApi,
    }),
    [
      dismissConflictNotice,
      dismissMachinesDropped,
      createScreen,
      create.isPending,
      renameScreen,
      setScreenEmoji,
      removeScreen,
      isRemovingScreen,
      actionError,
      dismissActionError,
      getActiveTreeApi,
    ],
  );

  return (
    <ScreensActionsContext.Provider value={actions}>
      <ScreensContext.Provider value={value}>{children}</ScreensContext.Provider>
    </ScreensActionsContext.Provider>
  );
}
