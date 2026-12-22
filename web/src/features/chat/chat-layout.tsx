import { useRef, useState } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Outlet } from "@tanstack/react-router";
import { RobotIcon, PlusIcon, SparkleIcon, TerminalIcon, XIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { requestConfirm } from "@/components/confirm-dialog";
import { NoticeBar } from "@/components/notice";
import { Spinner } from "@/components/ui/spinner";
import { Content, Panel, PanelHeader } from "@/components/panel";
import { formatArchiveCleanup } from "@/features/sessions/sessions-layout";
import { ApiError, errorText } from "@/api/errors";
import { formatRelative } from "@/lib/format";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { MachineLink, useMachineNavigate, useSectionPath } from "@/app/machine-route";
import { clearApiChat } from "./api-chat-store";
import { useChatList } from "./use-chat-list";

export { useChatList };

export function ChatLayout() {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const navigate = useMachineNavigate();
  const queryClient = useQueryClient();
  // As the home writes it, on whichever machine this is (`/m/<machine>/chat/…`).
  const pathname = useSectionPath();
  const { data: chats, isPending } = useChatList();
  const detailOpen = pathname !== "/chat";
  const [notice, setNotice] = useState<{ message: string; signal: "failed" | "warn" } | null>(null);
  const confirmingRef = useRef(false);

  const remove = useMutation({
    mutationFn: async (chat: { kind: "claude" | "codex" | "api"; id: string }) => {
      if (chat.kind === "api") {
        const res = await api.DELETE("/api/api-chats/{id}", { params: { path: { id: chat.id } } });
        if (res.error) throw new ApiError(res.error);
        return { chat, result: undefined };
      } else {
        const res = await api.POST("/api/sessions/{source}/{id}/archive", {
          params: { path: { source: chat.kind, id: chat.id } },
        });
        if (res.error) throw new ApiError(res.error);
        return { chat, result: res.data };
      }
    },
    onSuccess: ({ chat, result }) => {
      if (chat.kind === "api") clearApiChat(machine, chat.id);
      const cleanup = formatArchiveCleanup(result, t);
      if (cleanup) setNotice({ message: cleanup, signal: "warn" });
      void queryClient.invalidateQueries({ queryKey: mq(machine, "chats") });
      if (pathname.includes(chat.id)) void navigate({ to: "/chat" });
    },
    onError: (err: Error) => setNotice({ message: t("archive failed: {{msg}}", { msg: errorText(err) }), signal: "failed" }),
  });

  const handleRemove = async (chat: { kind: "claude" | "codex" | "api"; id: string; title: string }) => {
    if (remove.isPending || confirmingRef.current) return;
    if (chat.kind === "api") {
      confirmingRef.current = true;
      let ok = false;
      try {
        ok = await requestConfirm(t('Delete "{{title}}"? This cannot be undone.', { title: chat.title }), {
          title: t("delete chat"),
          confirmLabel: t("delete"),
          danger: true,
        });
      } finally {
        confirmingRef.current = false;
      }
      if (!ok || remove.isPending) return;
    }
    remove.mutate(chat);
  };

  return (
    <>
      <Panel collapseKey="chat" className={detailOpen ? "max-md:hidden" : ""}>
        <PanelHeader
          title={t("Instant Chat")}
          extra={
            <MachineLink
              to="/chat/new"
              title={t("new chat")}
              className="flex size-5 items-center justify-center rounded text-muted hover:bg-hover hover:text-fg"
            >
              <PlusIcon className="size-3.5" />
            </MachineLink>
          }
        />
        {notice && (
          <NoticeBar signal={notice.signal} message={notice.message} onDismiss={() => setNotice(null)} />
        )}
        <div className="min-h-0 flex-1 overflow-y-auto">
          {isPending && <Spinner />}
          {chats?.map((chat) => (
            <div key={`${chat.kind}-${chat.id}`} className="group relative">
              <MachineLink
                to={
                  chat.kind === "claude"
                    ? "/chat/claude/$id"
                    : chat.kind === "codex"
                      ? "/chat/codex/$id"
                      : "/chat/api/$id"
                }
                params={{ id: chat.id }}
                className="block w-full border-b border-border/50 px-2.5 py-1.5 text-left hover:bg-hover max-md:pr-11 pointer-coarse:pr-11 any-pointer-coarse:pr-11"
                activeProps={{ className: "bg-hover" }}
              >
                <div className="flex items-center gap-1.5">
                  {chat.kind === "claude" ? (
                    <SparkleIcon className="size-3 shrink-0 text-accent" />
                  ) : chat.kind === "codex" ? (
                    <TerminalIcon className="size-3 shrink-0 text-muted" />
                  ) : (
                    <RobotIcon className="size-3 shrink-0 text-muted" />
                  )}
                  <span className="min-w-0 flex-1 truncate text-xs">{chat.title}</span>
                </div>
                <div className="mt-0.5 flex items-center gap-1.5 pl-4.5">
                  <span className="truncate font-mono text-2xs text-faint">
                    {chat.model ?? t("{{kind}} subscription", { kind: chat.kind })}
                  </span>
                  <span className="ml-auto shrink-0 font-mono text-2xs text-faint">
                    {formatRelative(chat.updatedAt)}
                  </span>
                </div>
              </MachineLink>
              <button
                type="button"
                disabled={remove.isPending}
                title={chat.kind === "api" ? t("delete chat") : t("archive chat")}
                aria-label={chat.kind === "api" ? t("delete chat") : t("archive chat")}
                onClick={() => {
                  void handleRemove(chat);
                }}
                data-signal="failed"
                className="absolute top-1 right-1 flex size-4.5 items-center justify-center rounded bg-panel text-muted opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 hover:text-danger focus-visible:opacity-100 disabled:cursor-wait group-hover:disabled:opacity-40 group-focus-within:disabled:opacity-40 focus-visible:disabled:opacity-40 max-md:top-1/2 max-md:right-1 max-md:size-9 max-md:-translate-y-1/2 max-md:bg-transparent max-md:opacity-100 max-md:disabled:opacity-40 pointer-coarse:top-1/2 pointer-coarse:right-1 pointer-coarse:size-9 pointer-coarse:-translate-y-1/2 pointer-coarse:bg-transparent pointer-coarse:opacity-100 pointer-coarse:disabled:opacity-40 any-pointer-coarse:top-1/2 any-pointer-coarse:right-1 any-pointer-coarse:size-9 any-pointer-coarse:-translate-y-1/2 any-pointer-coarse:bg-transparent any-pointer-coarse:opacity-100 any-pointer-coarse:disabled:opacity-40"
              >
                <XIcon className="size-3 max-md:size-4 pointer-coarse:size-4 any-pointer-coarse:size-4" />
              </button>
            </div>
          ))}
          {chats && chats.length === 0 && (
            // A link on every width: on a phone it is the only way from the
            // empty list to the form, and on desktop it opens the same form
            // the content column already shows.
            <MachineLink to="/chat/new" className="block p-3 font-mono text-2xs text-faint">
              {t("no chats yet — start one →")}
            </MachineLink>
          )}
        </div>
      </Panel>
      <Content className={detailOpen ? "" : "max-md:hidden"}>
        <Outlet />
      </Content>
    </>
  );
}
