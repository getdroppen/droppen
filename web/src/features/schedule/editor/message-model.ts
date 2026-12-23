/*
 * The form of a task that sends a message to a session, without its controls:
 * what it holds, how a task is read into it, and what is sent when it is saved.
 */
import type { components } from "@/api/schema";
import type { SendMessageSchedule } from "../approval-model";
import { commonCreate, commonOf, commonUpdate, copyCommon, localInputOf, nameOf, newCommon, type CommonForm } from "./editor-model";

type ScheduleCreate = components["schemas"]["ScheduleCreate"];
type ScheduleUpdate = components["schemas"]["ScheduleUpdate"];
type IfBusy = components["schemas"]["ScheduleIfBusy"];

/** What the device takes, in bytes. */
export const MESSAGE_LIMIT = 16 * 1024;

export interface MessageForm extends CommonForm {
  /** The session's ref. */
  target: string;
  message: string;
  ifBusy: IfBusy;
}

const HOUR_MS = 3_600_000;

/** Most are "tell it later": once, at the next hour that is not just about to strike. */
export function newMessage(target: string, nowMs: number): MessageForm {
  const common = newCommon();
  const at = new Date(nowMs + HOUR_MS + HOUR_MS / 4);
  at.setMinutes(0, 0, 0);
  const when = { ...common.when, kind: "once" as const, at: localInputOf(at.getTime()), hour: at.getHours(), minute: 0 };
  return { ...common, when, target, message: "", ifBusy: "queue" };
}

export function messageOf(schedule: SendMessageSchedule): MessageForm {
  const { target, message, ifBusy } = schedule.action;
  return { ...commonOf(schedule), target, message, ifBusy: ifBusy ?? "queue" };
}

export function copyMessage(schedule: SendMessageSchedule, name: string, nowMs: number): MessageForm {
  return { ...messageOf(schedule), ...copyCommon(schedule, name, nowMs) };
}

export const messageName = (form: Pick<MessageForm, "name" | "message">) => nameOf({ name: form.name, prompt: form.message });

export function isTooLong(message: string): boolean {
  return new TextEncoder().encode(message.trim()).length > MESSAGE_LIMIT;
}

const actionOf = ({ target, message, ifBusy }: MessageForm): SendMessageSchedule["action"] => ({
  kind: "send_message",
  target,
  message: message.trim(),
  ...(ifBusy === "queue" ? {} : { ifBusy }),
});

/** `POST /api/schedules` */
export function createMessageBody(form: MessageForm): ScheduleCreate {
  const name = messageName(form);
  return { ...(name ? { name } : {}), ...commonCreate(form), action: actionOf(form) };
}

/** `PATCH /api/schedules/{id}`: only what the form changed, on top of `latest`; the action goes whole. Null when nothing was. */
export function updateMessageBody(form: MessageForm, opened: SendMessageSchedule, latest: SendMessageSchedule): ScheduleUpdate | null {
  const untouched = messageOf(opened);
  const body = commonUpdate(form, messageName(form), opened, latest);
  const mine = {
    ...(form.target !== untouched.target ? { target: form.target } : {}),
    ...(form.message !== untouched.message ? { message: form.message } : {}),
    ...(form.ifBusy !== untouched.ifBusy ? { ifBusy: form.ifBusy } : {}),
  };
  if (Object.keys(mine).length > 0) body.action = actionOf({ ...messageOf(latest), ...mine });
  return Object.keys(body).length > 0 ? body : null;
}
