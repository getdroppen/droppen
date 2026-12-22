import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";
import { CaretLeftIcon, CircleNotchIcon, PaperPlaneTiltIcon } from "@phosphor-icons/react";
import { memo, useCallback, useEffect, useLayoutEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { DiagramRendering, drawsDiagrams, Markdown, MathRendering } from "@/components/markdown";
import { Badge } from "@/components/ui/badge";
import { Spinner } from "@/components/ui/spinner";
import { autoGrowTextarea, cancelAutoGrowTextarea, useEnterSendsModifier } from "@/features/sessions/composer-controls";
import { startApiChatTurn, useApiChatDraft, useApiChatStream } from "@/features/chat/api-chat-store";
import { takePendingMessage } from "@/features/chat/pending-message";
import { cn } from "@/lib/cn";
import { useUnsavedState } from "@/lib/unsaved-state";
import { isSendChord, isSendKeydown } from "@/lib/ime";
import { useApi, useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { usePrefs } from "@/lib/machines/queries";
import { mq } from "@/lib/machines/query";
import { usePaneVisible } from "@/lib/pane-visibility";
import { MachineLink } from "@/app/machine-route";

interface StoredApiChatMessage {
  readonly role: "user" | "assistant";
  readonly content: string;
  readonly at: string;
}

export function ApiChatView() {
  // The home's `/chat/api/$id` or another machine's: the same page.
  const { id } = useParams({ strict: false }) as { id: string };
  const machine = useMachine();
  return <ApiChatViewInner key={`${machine}:${id}`} id={id} />;
}

const ApiChatMessage = memo(function ApiChatMessage({
  role,
  content,
  model,
  bubble,
  streaming,
}: {
  role: "user" | "assistant";
  content: string;
  model: string;
  bubble: boolean;
  streaming: boolean;
}) {
  const { t } = useTranslation();
  const isUser = role === "user";
  const spinner = streaming && <CircleNotchIcon className="mt-1 size-3 animate-spin text-muted" />;
  const inner = isUser ? (
    <div className="whitespace-pre-wrap text-xs">{content}</div>
  ) : (
    <div className="text-xs">
      <Markdown text={content} streaming={streaming} />
      {spinner}
    </div>
  );
  return (
    <div className={cn("mb-3 flex flex-col", bubble && (isUser ? "items-end" : "items-start"))}>
      <div className="mb-0.5 font-mono text-2xs text-faint">{isUser ? t("you") : model}</div>
      {bubble ? (
        <div
          className={cn(
            "max-w-[85%] rounded-lg border px-3 py-2",
            isUser ? "border-accent/25 bg-accent/10" : "border-border bg-panel",
          )}
        >
          {inner}
        </div>
      ) : isUser ? (
        <div className="whitespace-pre-wrap rounded border border-accent/20 bg-accent/5 px-2.5 py-1.5 text-xs">
          {content}
        </div>
      ) : (
        inner
      )}
    </div>
  );
});

const ApiChatHistory = memo(function ApiChatHistory({
  messages,
  model,
  bubble,
}: {
  messages: readonly StoredApiChatMessage[];
  model: string;
  bubble: boolean;
}) {
  return (
    <>
      {messages.map((m, i) => (
        <ApiChatMessage
          key={i}
          role={m.role}
          content={m.content}
          model={model}
          bubble={bubble}
          streaming={false}
        />
      ))}
    </>
  );
});

const ApiChatInput = memo(function ApiChatInput({
  machine,
  id,
  model,
  busy,
  onSubmit,
}: {
  machine: MachineKey;
  id: string;
  model: string;
  busy: boolean;
  onSubmit: (message: string) => void;
}) {
  const { t } = useTranslation();
  const [text, setText] = useApiChatDraft(machine, id);
  useUnsavedState("api-chat-draft", text.trim().length > 0);
  const enterSendsModifier = useEnterSendsModifier();
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  useEffect(() => autoGrowTextarea(textareaRef.current), [text]);
  useEffect(() => () => cancelAutoGrowTextarea(textareaRef.current), []);

  const submit = () => {
    const message = text.trim();
    if (!message || busy) return;
    setText("");
    onSubmit(message);
  };

  return (
    <div className="flex items-end gap-2 p-2">
      <textarea
        ref={textareaRef}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          // A held Enter sends once; its repeats are not newlines either.
          if (e.repeat && isSendChord(e, enterSendsModifier)) {
            e.preventDefault();
            return;
          }
          if (!isSendKeydown(e, enterSendsModifier)) return;
          e.preventDefault();
          submit();
        }}
        rows={2}
        data-field-sizing="content"
        placeholder={t("message {{model}}…", { model })}
        className="max-h-40 min-h-[calc(2lh+0.75rem+2px)] flex-1 resize-none rounded border border-border bg-bg px-2 py-1.5 text-xs text-fg [field-sizing:content] placeholder:text-faint focus:border-fg focus:outline-none md:max-h-72"
      />
      <button
        type="button"
        onClick={submit}
        disabled={busy || !text.trim()}
        title={t("send")}
        data-variant="primary"
        className="flex size-7 shrink-0 items-center justify-center bg-fg text-bg hover:bg-fg/85 disabled:opacity-40"
      >
        {busy ? (
          <CircleNotchIcon className="size-3.5 animate-spin" />
        ) : (
          <PaperPlaneTiltIcon className="size-3.5" />
        )}
      </button>
    </div>
  );
});

export function ApiChatViewInner({ id }: { id: string }) {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const paneVisible = usePaneVisible();
  const queryClient = useQueryClient();
  const { streaming, pendingUser, pendingBaseLen, sendError, busy } = useApiChatStream(
    machine,
    id,
    paneVisible,
    queryClient,
  );
  useUnsavedState("streaming-reply", streaming !== null || pendingUser !== null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const stickToBottom = useRef(true);
  const chatLenRef = useRef(0);

  const { data: chat, isPending } = useQuery({
    queryKey: mq(machine, "api-chat", id),
    queryFn: async () => {
      const res = await api.GET("/api/api-chats/{id}", { params: { path: { id } } });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
  });
  chatLenRef.current = chat?.messages.length ?? 0;
  const { data: prefs } = usePrefs();
  const bubble = prefs?.transcriptStyle === "bubble";
  const renderMath = prefs?.math !== "source";
  const renderDiagrams = drawsDiagrams(prefs);

  const send = useCallback(
    (message: string) => {
      startApiChatTurn({
        machine,
        id,
        text: message,
        baseLen: chatLenRef.current,
        queryClient,
      });
    },
    [id, machine, queryClient],
  );

  // First message stashed by the new-chat form arrives here after navigation.
  useEffect(() => {
    const pending = takePendingMessage(machine, id);
    if (pending) send(pending);
  }, [machine, id, send]);

  useLayoutEffect(() => {
    if (!paneVisible) return;
    const el = scrollRef.current;
    if (el && stickToBottom.current) el.scrollTop = el.scrollHeight;
  }, [paneVisible, chat, streaming, pendingUser]);

  if (isPending) return <Spinner className="flex-1" />;
  if (!chat) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-2">
        <div className="font-mono text-xs text-muted">{t("this chat is gone")}</div>
        <MachineLink to="/chat" className="font-mono text-2xs text-accent hover:underline">
          {t("back to chats")}
        </MachineLink>
      </div>
    );
  }

  // Track user-turn and assistant-reply persistence separately: the server
  // writes the user message before streaming starts, so a mid-stream refetch
  // can return N+1 messages while the reply is still arriving.
  const replyPersisted = pendingBaseLen !== null && chat.messages.length >= pendingBaseLen + 2;
  const userPersisted =
    replyPersisted ||
    (pendingBaseLen !== null &&
      pendingUser !== null &&
      chat.messages.length >= pendingBaseLen + 1 &&
      chat.messages[pendingBaseLen]?.role === "user" &&
      chat.messages[pendingBaseLen]?.content === pendingUser);
  const showPending = !userPersisted && pendingUser !== null;
  const showStreaming = !replyPersisted && streaming !== null;
  const isEmpty = chat.messages.length === 0 && !showPending && !showStreaming;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <header className="flex shrink-0 items-center gap-2 border-b border-border bg-panel px-3 py-1.5">
        <MachineLink
          to="/chat"
          title={t("back")}
          className="flex size-6 shrink-0 items-center justify-center rounded text-muted hover:bg-hover md:hidden"
        >
          <CaretLeftIcon className="size-4" />
        </MachineLink>
        <span className="min-w-0 flex-1 truncate text-xs font-medium">{chat.title}</span>
        <Badge variant="outline">{chat.model}</Badge>
      </header>
      <div
        ref={scrollRef}
        onScroll={() => {
          if (!paneVisible) return;
          const el = scrollRef.current;
          if (el) stickToBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
        }}
        className="min-h-0 flex-1 overflow-y-auto px-3 py-2"
      >
        <MathRendering.Provider value={renderMath}>
          <DiagramRendering.Provider value={renderDiagrams}>
            <ApiChatHistory messages={chat.messages} model={chat.model} bubble={bubble} />
            {showPending && (
              <ApiChatMessage
                role="user"
                content={pendingUser}
                model={chat.model}
                bubble={bubble}
                streaming={false}
              />
            )}
            {showStreaming && (
              <ApiChatMessage
                role="assistant"
                content={streaming}
                model={chat.model}
                bubble={bubble}
                streaming
              />
            )}
          </DiagramRendering.Provider>
        </MathRendering.Provider>
        {isEmpty && (
          <div className="p-3 font-mono text-2xs text-faint">{t("no messages yet")}</div>
        )}
      </div>
      <div className="pb-safe shrink-0 border-t border-border bg-panel">
        {sendError && (
          <div data-signal="failed" className="border-b border-border/50 px-3 py-1 font-mono text-2xs text-danger">
            {sendError}
          </div>
        )}
        <ApiChatInput machine={machine} id={id} model={chat.model} busy={busy} onSubmit={send} />
      </div>
    </div>
  );
}
