/**
 * The product tour's made-up world: whose computers these are, what they are
 * called, the projects on them, and small builders for the transcripts.
 *
 * The homepage, both READMEs and the social card show pictures of it
 * (`scripts/product-shots.mjs`), so it is written twice, in English and in
 * Chinese: a picture never mixes the two.
 */
import i18next from "i18next";
import type { Clock } from "../datasets/common";
import { createTranscriptItem, type TranscriptItem } from "../datasets/sessions";

export const TOUR_HOME = "/Users/dev";
export const TOUR_CODE = `${TOUR_HOME}/code`;
export const TOUR_EMAIL = "dev@example.com";
export const TOUR_VERSION = "0.2.163";

/** The three computers of the account. The first is the Mac the app's window is on. */
export const TOUR_MACBOOK = { id: "m-q8r2t9w3k5n7v8x2", name: "MacBook Pro", hostname: "macbook" } as const;
export const TOUR_SERVER = { id: "m-h9c4p8z2w6t3k9r8", name: "Linux server", hostname: "server" } as const;
export const TOUR_MINI = { id: "m-v8n3x9q2r7k8w4t9", name: "Mac mini", hostname: "mini" } as const;

export const CLAUDE_MODEL = "claude-opus-5-6";
export const CODEX_MODEL = "gpt-6.3-astra";

/** `en` or its Chinese, as the page's language is when the scenario is built. */
export function say(en: string, zh: string): string {
  return i18next.language?.startsWith("zh") ? zh : en;
}

/** What `npm run <script>` prints before the script's own output. */
export const npmHeader = (project: string, version: string, script: string, command: string) => [`> ${project}@${version} ${script}`, `> ${command}`, ""];

/** One step of a transcript, `at` minutes ago. */
export interface TranscriptBuilder {
  user(at: number, text: string): void;
  agent(at: number, text: string): void;
  /** A tool call and, unless `result` is `null` (still running), what came back. */
  tool(at: number, call: ToolCall): void;
  readonly items: TranscriptItem[];
}

export interface ToolCall {
  readonly name: string;
  /** What the row says: a path, a command (`$ …`), or what the command is for. */
  readonly text: string;
  readonly meta?: string;
  readonly detail?: string;
  readonly result: string | null;
  readonly failed?: string;
  readonly patch?: { readonly start: number; readonly lines: readonly string[] };
}

/** `clock` is the scenario's; `model` signs what the agent says. */
export function transcript(clock: Clock, id: string, model: string): TranscriptBuilder {
  const items: TranscriptItem[] = [];
  let calls = 0;
  return {
    items,
    user(at, text) {
      items.push(createTranscriptItem({ role: "user", text, timestamp: clock.minutesAgo(at) }));
    },
    agent(at, text) {
      items.push(createTranscriptItem({ role: "assistant", text, model, timestamp: clock.minutesAgo(at) }));
    },
    tool(at, call) {
      calls += 1;
      const toolUseId = `tu-${id}-${calls}`;
      items.push(
        createTranscriptItem({
          role: "assistant",
          kind: "tool_use",
          toolName: call.name,
          toolUseId,
          model,
          text: call.text,
          meta: call.meta ?? null,
          detail: call.detail ?? null,
          timestamp: clock.minutesAgo(at),
        }),
      );
      if (call.result === null) return;
      const { patch } = call;
      items.push(
        createTranscriptItem({
          role: "user",
          kind: "tool_result",
          toolName: call.name,
          resultOf: toolUseId,
          text: call.result.split("\n", 1)[0] ?? "",
          detail: call.result,
          isError: call.failed !== undefined,
          meta: call.failed ?? null,
          ...(patch
            ? {
                structuredPatch: [
                  {
                    oldStart: patch.start,
                    oldLines: patch.lines.filter((l) => !l.startsWith("+")).length,
                    newStart: patch.start,
                    newLines: patch.lines.filter((l) => !l.startsWith("-")).length,
                    lines: [...patch.lines],
                  },
                ],
              }
            : {}),
          timestamp: clock.minutesAgo(at),
        }),
      );
    },
  };
}
