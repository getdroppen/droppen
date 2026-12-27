import { useCallback, useEffect, useRef, useState, type MouseEvent } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useSearch } from "@tanstack/react-router";
import { useMachineNavigate } from "@/app/machine-route";
import { CaretLeftIcon, PlusIcon, TerminalWindowIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import type { components } from "@/api/schema";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { Spinner } from "@/components/ui/spinner";
import { requestPrompt } from "@/components/confirm-dialog";
import { NoticeBar } from "@/components/notice";
import { Content, Panel, PanelHeader } from "@/components/panel";
import {
  createPreMountInputTracker,
  type PreMountInputTracker,
} from "@/features/terminals/early-input";
import {
  canRestoreButtonFocus,
  hasBlockingOverlay,
  isTerminalEscapeChord,
  isTouchOrMobile,
  terminalEscapeAriaShortcut,
  terminalEscapeShortcut,
} from "@/features/terminals/focus";
import { XtermPane } from "@/features/terminals/lazy-xterm-pane";
import { useCopy } from "@/lib/clipboard";
import { basename, formatRelative } from "@/lib/format";
import { useApi, useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { useTerminals } from "@/lib/machines/queries";
import { mq } from "@/lib/machines/query";
import { usePaneTreeVisible } from "@/lib/pane-visibility";
import { useVisited } from "@/lib/use-visited";

export interface TerminalsSearch {
  id?: string;
}

type TerminalInfo = components["schemas"]["TerminalInfo"];

function BackToTerminalListButton({ onClick }: { onClick: () => void }) {
  const { t: tr } = useTranslation();
  return (
    <button
      type="button"
      onClick={onClick}
      className="inline-flex h-8 items-center gap-1.5 border border-border-strong bg-bg px-3 font-mono text-2xs font-medium text-fg hover:bg-hover pointer-coarse:h-11"
    >
      <CaretLeftIcon className="size-3.5" />
      {tr("back to terminal list")}
    </button>
  );
}

export function TerminalsView() {
  const api = useApi();
  const machine = useMachine();
  const { t: tr } = useTranslation();
  // The home's `/terminals` or another machine's: the same page.
  const { id: activeId } = useSearch({ strict: false }) as TerminalsSearch;
  const navigate = useMachineNavigate();
  const queryClient = useQueryClient();

  const { data, isPending, error } = useTerminals({ strict: true, refetchInterval: 15_000 });
  const terminals = data?.terminals ?? [];

  const [createError, setCreateError] = useState<string | null>(null);
  const [copyFailed, setCopyFailed] = useState<string | null>(null);
  const [focusRequest, setFocusRequest] = useState<{
    id: string;
    machine: MachineKey;
    token: number;
    preMount?: PreMountInputTracker;
  } | null>(null);
  const [restoreCreateFocus, setRestoreCreateFocus] = useState(false);
  const paneTreeVisible = usePaneTreeVisible();
  const paneTreeVisibleRef = useRef(paneTreeVisible);
  paneTreeVisibleRef.current = paneTreeVisible;
  const focusSeqRef = useRef(0);
  const machineRef = useRef(machine);
  machineRef.current = machine;
  const pendingCreatePreMountRef = useRef<PreMountInputTracker | null>(null);
  const focusRequestRef = useRef(focusRequest);
  focusRequestRef.current = focusRequest;
  const unmountedRef = useRef(false);
  const creatingRef = useRef(false);
  const createButtonRef = useRef<HTMLButtonElement>(null);
  const backButtonRef = useRef<HTMLButtonElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const terminalAreaRef = useRef<HTMLDivElement>(null);
  const prevSelectionRef = useRef<{ machine: MachineKey; activeId: string | undefined }>({ machine, activeId });
  const { copy: copyTerminalId } = useCopy({
    onSuccess: () => setCopyFailed(null),
    onError: (value) => setCopyFailed(value),
  });

  const create = useMutation({
    mutationFn: async (preMount: PreMountInputTracker | null) => {
      const targetMachine = machine;
      const res = await api.POST("/api/terminals", { body: {} });
      if (res.error) throw new ApiError(res.error);
      return { terminal: res.data, machine: targetMachine, preMount };
    },
    onSuccess: ({ terminal: t, machine: targetMachine, preMount }) => {
      if (pendingCreatePreMountRef.current === preMount) pendingCreatePreMountRef.current = null;
      setCreateError(null);
      setRestoreCreateFocus(false);
      queryClient.setQueryData(
        mq(targetMachine, "terminals"),
        (prev: { terminals: TerminalInfo[] } | undefined) =>
          prev
            ? {
                ...prev,
                terminals: prev.terminals.some((x) => x.id === t.id) ? prev.terminals : [t, ...prev.terminals],
              }
            : { terminals: [t] },
      );
      void queryClient.invalidateQueries({ queryKey: mq(targetMachine, "terminals") });
      if (machineRef.current === targetMachine && !unmountedRef.current && paneTreeVisibleRef.current) {
        if (preMount?.isCancelled()) {
          setFocusRequest((prev) => {
            prev?.preMount?.cancel();
            return null;
          });
        } else {
          setFocusRequest((prev) => {
            prev?.preMount?.cancel();
            return { id: t.id, machine: targetMachine, token: ++focusSeqRef.current, preMount: preMount ?? undefined };
          });
        }
        void navigate({ to: "/terminals", search: { id: t.id } });
      } else {
        preMount?.cancel();
      }
    },
    // The server's own sentence when it wrote one (`hint`), else its code.
    onError: (err: Error, preMount) => {
      if (pendingCreatePreMountRef.current === preMount) pendingCreatePreMountRef.current = null;
      preMount?.cancel();
      setCreateError(tr("create failed: {{msg}}", { msg: errorText(err) }));
      setRestoreCreateFocus(true);
    },
  });

  const handleCreate = (e: MouseEvent<HTMLButtonElement>) => {
    if (creatingRef.current || create.isPending) return;
    creatingRef.current = true;
    // Drop focus from "+" immediately so Space/Enter typed while creating or
    // lazy-loading xterm never re-triggers the button.
    e.currentTarget.blur();
    pendingCreatePreMountRef.current?.cancel();
    const preMount = !isTouchOrMobile() && paneTreeVisibleRef.current ? createPreMountInputTracker() : null;
    pendingCreatePreMountRef.current = preMount;
    create.mutate(preMount, {
      onSettled: () => {
        creatingRef.current = false;
      },
    });
  };

  const handleSelect = (id: string, e: MouseEvent<HTMLButtonElement>) => {
    if (!isTouchOrMobile()) {
      e.currentTarget.blur();
      pendingCreatePreMountRef.current?.cancel();
      pendingCreatePreMountRef.current = null;
      const preMount = paneTreeVisibleRef.current ? createPreMountInputTracker() : undefined;
      setFocusRequest((prev) => {
        prev?.preMount?.cancel();
        return { id, machine, token: ++focusSeqRef.current, preMount };
      });
    }
    void navigate({ to: "/terminals", search: { id } });
  };

  const handleFocusHandled = useCallback((token: number) => {
    setFocusRequest((prev) => (prev?.token === token ? null : prev));
  }, []);

  const rename = useMutation({
    mutationFn: async ({ id, title }: { id: string; title: string }) => {
      const res = await api.PATCH("/api/terminals/{id}", {
        params: { path: { id } },
        body: { title },
      });
      if (res.error) throw new Error(res.error.error);
    },
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: mq(machine, "terminals") }),
  });

  const kill = useMutation({
    mutationFn: async (id: string) => {
      const res = await api.DELETE("/api/terminals/{id}", { params: { path: { id } } });
      if (res.error) throw new Error(res.error.error);
      return id;
    },
    onSuccess: (id) => {
      void queryClient.invalidateQueries({ queryKey: mq(machine, "terminals") });
      if (id === activeId) void navigate({ to: "/terminals", search: {} });
    },
  });

  // The app's own prompt: the macOS app's webview answers `window.prompt` with nothing, unseen.
  const doRename = async (t: TerminalInfo) => {
    const title = await requestPrompt(tr("terminal name:"), { value: t.title, title: tr("rename terminal"), confirmLabel: tr("rename") });
    if (title) rename.mutate({ id: t.id, title });
  };

  const active = terminals.find((t) => t.id === activeId);
  const missing = Boolean(activeId && data && !active);

  // Drop any unconsumed focus request and pre-mount tracker if the route moved to another terminal or device.
  useEffect(() => {
    const prev = prevSelectionRef.current;
    prevSelectionRef.current = { machine, activeId };
    if (prev.machine !== machine) {
      pendingCreatePreMountRef.current?.cancel();
      pendingCreatePreMountRef.current = null;
      setFocusRequest((cur) => {
        cur?.preMount?.cancel();
        return null;
      });
      setRestoreCreateFocus(false);
      return;
    }
    if (prev.activeId !== activeId && focusRequest && focusRequest.id !== activeId) {
      setFocusRequest((cur) => {
        cur?.preMount?.cancel();
        return null;
      });
    }
  }, [machine, activeId, focusRequest]);

  // Void any pending pre-mount tracker when this view is hidden behind another screen or overlay.
  useEffect(() => {
    if (paneTreeVisible) return;
    pendingCreatePreMountRef.current?.cancel();
    pendingCreatePreMountRef.current = null;
    setFocusRequest((cur) => {
      cur?.preMount?.cancel();
      return null;
    });
  }, [paneTreeVisible]);

  // Cancel any pending pre-mount tracker when leaving the page.
  useEffect(() => {
    unmountedRef.current = false;
    return () => {
      unmountedRef.current = true;
      pendingCreatePreMountRef.current?.cancel();
      pendingCreatePreMountRef.current = null;
      focusRequestRef.current?.preMount?.cancel();
    };
  }, []);

  // Restore focus to "+" once creation fails and the button is enabled again.
  useEffect(() => {
    if (!restoreCreateFocus || create.isPending) return;
    setRestoreCreateFocus(false);
    if (canRestoreButtonFocus(createButtonRef.current)) {
      createButtonRef.current?.focus();
    }
  }, [restoreCreateFocus, create.isPending]);

  // Cmd+Shift+F6 (macOS) / Ctrl+Shift+F6 (elsewhere) moves keyboard focus between
  // the active terminal and the list panel, caught before xterm consumes it while
  // leaving bare F6 and Shift+F6 untouched for terminal programs (htop, mc, ...).
  useEffect(() => {
    if (!paneTreeVisible || !activeId || missing) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || !isTerminalEscapeChord(event) || hasBlockingOverlay()) return;
      const activeEl = document.activeElement;
      const termArea = terminalAreaRef.current;
      const panelAside = createButtonRef.current?.closest("aside") ?? null;
      const collapsedAside =
        panelAside?.parentElement?.querySelector<HTMLElement>('[data-panel-collapsed="terminals"]') ?? null;

      if (activeEl instanceof Node && termArea?.contains(activeEl)) {
        const narrow =
          typeof window !== "undefined" &&
          typeof window.matchMedia === "function" &&
          window.matchMedia("(max-width: 767.98px)").matches;
        const activeRow =
          [...(listRef.current?.querySelectorAll<HTMLButtonElement>("[data-terminal-row]") ?? [])].find(
            (btn) => btn.dataset.terminalRow === activeId,
          ) ?? null;
        const target = narrow
          ? backButtonRef.current
          : collapsedAside
            ? collapsedAside.querySelector<HTMLButtonElement>("button:not(:disabled)")
            : (activeRow ?? (createButtonRef.current && !createButtonRef.current.disabled ? createButtonRef.current : null));
        if (!target) return;
        event.preventDefault();
        event.stopPropagation();
        target.focus();
        return;
      }

      const inList =
        activeEl instanceof Node &&
        (panelAside?.contains(activeEl) || collapsedAside?.contains(activeEl) || activeEl === backButtonRef.current);
      const onPageRoot = !activeEl || activeEl === document.body || activeEl === document.documentElement;
      if (inList || onPageRoot) {
        const textarea = termArea?.querySelector<HTMLElement>('[data-visible="true"] textarea');
        if (!textarea) return;
        event.preventDefault();
        event.stopPropagation();
        textarea.focus();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [paneTreeVisible, activeId, missing]);

  // Keep-alive, on the same rule as the app iframes and the screen frames: a
  // terminal's pane mounts the first time it is selected and then stays mounted
  // (hidden) so its scrollback, its socket and its selection survive switching
  // away and back.
  //
  // What it replaces is a pane per *listed* terminal, which is the thing that
  // made this view expensive. Every XtermPane is a full `Terminal` with a
  // 5000-line scrollback, its own WebGL context and its own websocket attached
  // to a live pty — so merely opening this route built all of that for every
  // terminal on the server, including the ones the user has never looked at,
  // and Chrome silently drops the oldest WebGL context past its per-page cap
  // (~16), leaving already-mounted terminals to fall back to the DOM renderer.
  // Nothing was gained: the server replays a full repaint on every attach
  // (`crates/droppen-server/src/terminals/routes.rs`), so a first selection paints straight
  // away without having been attached in advance.
  // Prune killed terminals, but only once the list has actually answered — an
  // empty `data` is "not loaded yet" and would unmount every pane on a refetch.
  const known = data ? terminals.map((t) => t.id) : null;
  const mounted = useVisited(activeId && known?.includes(activeId) ? activeId : null, known);

  const escapeShortcut = terminalEscapeShortcut();
  const escapeAriaShortcut = terminalEscapeAriaShortcut();
  const moveHint = tr("{{shortcut}} moves between terminal and list", { shortcut: escapeShortcut });

  return (
    <>
      <Panel collapseKey="terminals" className={activeId ? "max-md:hidden" : ""}>
        <PanelHeader
          title={tr("Terminals")}
          extra={
            <button
              ref={createButtonRef}
              type="button"
              aria-label={tr("new terminal")}
              title={`${tr("new terminal")} · ${moveHint}`}
              disabled={create.isPending}
              onClick={handleCreate}
              className="flex size-5 items-center justify-center text-muted hover:bg-hover hover:text-fg disabled:opacity-40"
            >
              <PlusIcon className="size-3.5" />
            </button>
          }
        />
        {copyFailed && (
          <NoticeBar
            role="status"
            signal="failed"
            message={tr("cannot copy · select it below")}
            copyValue={copyFailed}
            onDismiss={() => setCopyFailed(null)}
          />
        )}
        <div
          ref={listRef}
          role="region"
          aria-label={tr("Terminals")}
          aria-keyshortcuts={escapeAriaShortcut}
          className="min-h-0 flex-1 overflow-y-auto"
        >
          {isPending && <Spinner />}
          {terminals.map((t) => (
            <ContextMenu key={t.id}>
              <ContextMenuTrigger
                render={
                  <button
                    type="button"
                    data-terminal-row={t.id}
                    onClick={(e) => handleSelect(t.id, e)}
                    className={`flex w-full items-center gap-1.5 border-b border-border/50 px-2.5 py-1.5 text-left hover:bg-hover data-[popup-open]:bg-hover data-[popup-open]:ring-1 data-[popup-open]:ring-accent/40 data-[popup-open]:ring-inset ${
                      t.id === activeId ? "bg-hover" : ""
                    }`}
                  >
                    <TerminalWindowIcon className="size-3.5 shrink-0 text-ok/70" />
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-xs">{t.title}</span>
                      <span className="block truncate font-mono text-2xs text-faint">{basename(t.cwd)}</span>
                    </span>
                    <span className="shrink-0 font-mono text-2xs text-faint">
                      {formatRelative(t.createdAt)}
                    </span>
                  </button>
                }
              />
              <ContextMenuContent>
                <ContextMenuItem onClick={() => void doRename(t)}>{tr("rename")}</ContextMenuItem>
                <ContextMenuItem onClick={() => copyTerminalId(t.id)}>
                  {tr("copy terminal id")}
                </ContextMenuItem>
                <ContextMenuItem danger onClick={() => kill.mutate(t.id)}>
                  {tr("kill terminal")}
                </ContextMenuItem>
              </ContextMenuContent>
            </ContextMenu>
          ))}
          {createError && (
            <div data-signal="failed" className="border-b border-border px-3 py-2 font-mono text-2xs text-danger">
              {createError}
            </div>
          )}
          {!isPending && error && (
            <div data-testid="terminals-error" className="p-3 text-2xs text-warn">
              {errorText(error)}
            </div>
          )}
          {!isPending && !error && terminals.length === 0 && (
            <div className="p-3 text-2xs text-faint">{tr("no terminals — create one with +")}</div>
          )}
        </div>
      </Panel>
      <Content className={activeId ? "" : "max-md:hidden"}>
        {(active || missing || (activeId && !data && error)) && (
          <header className="flex h-8 shrink-0 items-center gap-2 border-b border-border bg-panel px-3 md:hidden">
            <button
              ref={backButtonRef}
              type="button"
              title={tr("back to terminal list")}
              aria-label={tr("back to terminal list")}
              onClick={() => void navigate({ to: "/terminals", search: {} })}
              className="flex size-6 shrink-0 items-center justify-center text-muted hover:bg-hover"
            >
              <CaretLeftIcon className="size-4" />
            </button>
            <span className="truncate font-mono text-xs">{active ? active.title : tr("Terminals")}</span>
          </header>
        )}
        <div
          ref={terminalAreaRef}
          role="region"
          aria-label={`${tr("Terminal")} · ${moveHint}`}
          aria-keyshortcuts={escapeAriaShortcut}
          className="min-h-0 flex-1"
        >
          {mounted.map((id) => (
            <XtermPane
              key={id}
              id={id}
              visible={id === activeId}
              focusToken={
                id === activeId && focusRequest?.id === id && focusRequest.machine === machine
                  ? focusRequest.token
                  : undefined
              }
              preMountInput={
                id === activeId && focusRequest?.id === id && focusRequest.machine === machine
                  ? focusRequest.preMount
                  : undefined
              }
              onFocusHandled={handleFocusHandled}
            />
          ))}
          {activeId && isPending && <Spinner />}
          {activeId && !isPending && !data && error && (
            <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
              <span className="font-mono text-xs text-warn">{errorText(error)}</span>
              <BackToTerminalListButton onClick={() => void navigate({ to: "/terminals", search: {} })} />
            </div>
          )}
          {missing && (
            <div data-terminal-missing="" className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
              <span className="font-mono text-xs text-muted">{tr("this terminal has exited")}</span>
              <BackToTerminalListButton onClick={() => void navigate({ to: "/terminals", search: {} })} />
            </div>
          )}
          {!activeId && (
            <div className="flex h-full items-center justify-center font-mono text-xs text-faint">
              {tr("select or create a terminal")}
            </div>
          )}
        </div>
      </Content>
    </>
  );
}
