import { useParams } from "@tanstack/react-router";
import { SessionDetailInner } from "@/features/sessions/session-detail";
import { useMachine } from "@/lib/machines/context";
import { sessionKey } from "@/lib/machines/key";

/** CLI instant chats are normal claude/codex sessions rendered in chat clothing. */
/** The home's `/chat/claude/$id` or another machine's: the same page. */
export function ClaudeChatView() {
  const { id } = useParams({ strict: false }) as { id: string };
  const machine = useMachine();
  return <SessionDetailInner key={sessionKey({ machine, source: "claude", id })} source="claude" id={id} chat />;
}

export function CodexChatView() {
  const { id } = useParams({ strict: false }) as { id: string };
  const machine = useMachine();
  return <SessionDetailInner key={sessionKey({ machine, source: "codex", id })} source="codex" id={id} chat />;
}
