/*
 * The composer: the one box a message is typed into, wherever it goes.
 *
 * A session's composer sends into that session; the new-session view's starts
 * one with it. Both are this component — the attachments (uploaded the moment
 * they are pasted, dropped or picked, so sending is instant later), the
 * textarea with its IME handling and its send key, the attach and photo
 * buttons, voice input (`features/voice-input/`), the chips row and the send
 * button — and only what the message is for differs, which the caller
 * supplies: the chips, the placeholder, what sending does and what the send
 * button says.
 */
import { ArrowUpIcon, CameraIcon, FileTextIcon, ListPlusIcon, CircleNotchIcon, PlusIcon, XIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { HostImage } from "@/components/host-file";
import { authHeader, noteUnauthorized } from "@/lib/auth";
import { cn } from "@/lib/cn";
import { formatBytes } from "@/lib/format";
import { isSendChord, isSendKeydown, useImeComposition } from "@/lib/ime";
import { useMachineRuntime } from "@/lib/machines/context";
import { registerUnsavedState, useUnsavedState } from "@/lib/unsaved-state";
import { useWidthChange } from "@/lib/use-width-change";
import { editableHere, insertAt } from "@/features/voice-input/insert";
import { useVoiceInput } from "@/features/voice-input/use-voice-input";
import { VoiceControls, VoiceNotice } from "@/features/voice-input/voice-button";
import { resizeCancelNow, VoiceCancelled } from "@/features/voice-input/cancel-notice";
import { VoiceModal } from "@/features/voice-input/voice-modal";
import { autoGrowTextarea, cancelAutoGrowTextarea, useEnterSendsModifier } from "./composer-controls";
import { CollapsedDangerBadge, useComposerCollapse } from "./composer-collapse";
import type { DraftAttachments } from "./draft-attachments";

/** How many attachments one message carries at most. */
export const MAX_ATTACHMENTS = 20;

/** How long an upload may go unanswered before it is given up on; a test sets its own. */
export const uploadTiming = { timeoutMs: 120_000 };

export interface ComposerAttachment {
  key: string;
  /** The file picked, pasted or dropped; null for one restored from a saved draft (already uploaded). */
  file: File | null;
  name: string;
  isImage: boolean;
  /** Object URL for image preview; empty for non-images and for restored images (drawn from the device). */
  preview: string;
  status: "uploading" | "ready" | "error";
  path?: string;
  error?: string;
}

/** An uploaded attachment as a draft keeps it: what the device answered, nothing of this page's. */
export interface StoredAttachment {
  path: string;
  name: string;
  isImage: boolean;
}

/** The uploaded attachments, as a message carries them. */
export function attachmentPaths(attachments: readonly ComposerAttachment[]): { images: string[]; files: string[] } {
  const ready = attachments.filter((a): a is ComposerAttachment & { path: string } => a.status === "ready" && !!a.path);
  return {
    images: ready.filter((a) => a.isImage).map((a) => a.path),
    files: ready.filter((a) => !a.isImage).map((a) => a.path),
  };
}

/** The uploaded attachments as a draft stores them. */
export function storedAttachments(attachments: readonly ComposerAttachment[]): StoredAttachment[] {
  return attachments.flatMap((a) => (a.status === "ready" && a.path ? [{ path: a.path, name: a.name, isImage: a.isImage }] : []));
}

/** A draft's attachments, back in the composer: uploaded already, so ready. */
export function restoredAttachments(stored: readonly StoredAttachment[]): ComposerAttachment[] {
  return stored.map((a, i) => ({ key: `restored-${i}-${a.path}`, file: null, name: a.name, isImage: a.isImage, preview: "", status: "ready", path: a.path }));
}

/**
 * A refused message's attachments put back beside the ones added since: the
 * refused ones first (they were there first, and the message is theirs), then
 * as many of the later ones as still fit under [`MAX_ATTACHMENTS`]; the later
 * ones that do not fit, apart, for the composer to drop and name. No
 * attachment twice.
 */
export function mergeBack(
  back: readonly ComposerAttachment[],
  now: readonly ComposerAttachment[],
  max: number = MAX_ATTACHMENTS,
): { kept: ComposerAttachment[]; dropped: ComposerAttachment[] } {
  const later = now.filter((a) => !back.some((b) => b.key === a.key));
  const room = Math.max(0, max - back.length);
  return { kept: [...back, ...later.slice(0, room)], dropped: later.slice(room) };
}

let attachmentSequence = 0;

/**
 * A composer's attachments, on the view's device: each file is uploaded
 * (`POST /api/uploads`, which needs no session) the moment it is added.
 *
 * With `shared` — a session's draft, which another pane may be composing too
 * (`draft-attachments.ts`) — the uploaded ones are that set's: each one is
 * added to it as it lands and taken out of it as it goes, and the list draws
 * the set, with this composer's own uploads still going, and failed, after it.
 */
export function useComposerAttachments(initial: () => ComposerAttachment[] = () => [], shared?: DraftAttachments) {
  const runtime = useMachineRuntime();
  const [attachments, setState] = useState<ComposerAttachment[]>(initial);
  // The files the last add had no room for, named (never dropped unsaid).
  const [refused, setRefused] = useState<string[]>([]);
  // A returned message's attachments with no room to come back ([`putBack`]): how many, and the message's id.
  const [held, setHeld] = useState<{ count: number; id?: string } | null>(null);
  const setHeldBack = (count: number, id?: string) => setHeld(count > 0 ? { count, id } : null);
  // The list as of the last change — what the next change starts from, and
  // `addFiles` counts its room in. Set here, not in a state updater: React
  // runs one of those at once only when nothing else on this component is
  // waiting to be drawn, so after a start's other updates its `take` would
  // land only at the next render, and a paste before then would still count
  // what was taken.
  const current = useRef(attachments);
  // The place each upload under way holds in the shared set, by key: given
  // back as it ends, or the moment it leaves the list (removed, cleared), not
  // when the network is done with it — a file can take its place at once.
  const places = useRef(new Map<string, () => void>());
  const update = (change: (prev: ComposerAttachment[]) => ComposerAttachment[]) => {
    const next = change(current.current);
    current.current = next;
    for (const [key, giveBack] of places.current) {
      if (next.some((a) => a.key === key)) continue;
      giveBack();
      places.current.delete(key);
    }
    setState(next);
  };
  // Closed, previews and all; its uploads still going land in the shared set
  // all the same, which writes them down with no pane open (`draft-attachments`).
  const closed = useRef(false);
  useEffect(() => {
    closed.current = false;
    return () => {
      closed.current = true;
      current.current.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
    };
  }, []);

  // Each upload going, to call off: removed, or given up on.
  const going = useRef(new Map<string, AbortController>());
  // Bounded: one that never answers — its pane closed, nothing drawing it — is
  // given up on, its place in a shared draft given back, once; its answer, if
  // it comes after all, adds nothing.
  const uploadOne = async (entry: ComposerAttachment & { file: File }) => {
    const release = registerUnsavedState("upload");
    const call = new AbortController();
    going.current.set(entry.key, call);
    const timer = setTimeout(() => call.abort(new DOMException("timed out", "TimeoutError")), uploadTiming.timeoutMs);
    const calledOff = new Promise<never>((_, reject) => call.signal.addEventListener("abort", () => reject(call.signal.reason), { once: true }));
    calledOff.catch(() => undefined);
    try {
      const form = new FormData();
      form.append("file", entry.file);
      // Multipart: outside the typed client, so the bearer token and the 401
      // handling its middleware does are both repeated here by hand. Sent on
      // the low-priority `blob` stream class so large uploads do not starve
      // RPC or terminal traffic over bridged channels.
      const res = await Promise.race([
        runtime.transport.fetch(new Request("/api/uploads", { method: "POST", headers: authHeader(), body: form, signal: call.signal }), { class: "blob" }),
        calledOff,
      ]);
      if (res.status === 401) noteUnauthorized("/api/uploads");
      const body = (await Promise.race([res.json(), calledOff])) as { path?: string; name?: string; isImage?: boolean; error?: string };
      if (!res.ok || !body.path) throw new Error(body.error ?? "upload failed");
      const path = body.path;
      update((prev) =>
        prev.map((a) =>
          a.key === entry.key ? { ...a, status: "ready", path, isImage: body.isImage ?? a.isImage, name: body.name ?? a.name } : a,
        ),
      );
      // Unless it was removed while it went up.
      const landed = current.current.find((a) => a.key === entry.key);
      if (landed) shared?.add({ path, name: landed.name, isImage: landed.isImage });
    } catch (err) {
      const error = err instanceof Error ? err.message : "upload failed";
      update((prev) => prev.map((a) => (a.key === entry.key ? { ...a, status: "error", error } : a)));
    } finally {
      clearTimeout(timer);
      going.current.delete(entry.key);
      places.current.get(entry.key)?.();
      places.current.delete(entry.key);
      release();
    }
  };

  // The shared set changed (here or in another pane): draw it, keeping this
  // composer's entries for what it already has (their previews), then its own
  // uploads still going and failed.
  useEffect(() => {
    if (!shared) return;
    const sync = () => {
      const prev = current.current;
      const here = new Map(prev.flatMap((a) => (a.status === "ready" && a.path ? [[a.path, a] as const] : [])));
      const kept = shared.ready().map((s): ComposerAttachment => here.get(s.path) ?? { key: `draft-${s.path}`, file: null, name: s.name, isImage: s.isImage, preview: "", status: "ready", path: s.path });
      const next = [...kept, ...prev.filter((a) => a.status !== "ready")];
      if (next.length === prev.length && next.every((a, i) => a === prev[i])) return;
      prev.forEach((a) => a.status === "ready" && a.preview && !kept.includes(a) && URL.revokeObjectURL(a.preview));
      update(() => next);
    };
    sync();
    return shared.subscribe(sync);
  }, [shared]);

  /** The ready ones among `list`, by path: what the shared set knows them by. */
  const pathsOf = (list: readonly ComposerAttachment[]) => storedAttachments(list).map((a) => a.path);

  // Uploads start the moment a file is added, so send is instant later. The
  // room is counted across every composer of a shared draft, uploads under way
  // included; what does not fit is named, not dropped unsaid.
  const addFiles = (incoming: Iterable<File>) => {
    const list = [...incoming];
    if (!list.length) return;
    const taken = shared ? shared.count() + current.current.filter((a) => a.status === "error").length : current.current.length;
    const room = Math.max(0, MAX_ATTACHMENTS - taken);
    setRefused(list.slice(room).map((file) => file.name));
    const entries = list.slice(0, room).map((file) => {
      const isImage = file.type.startsWith("image/");
      return {
        key: `${Date.now()}-${++attachmentSequence}-${Math.random().toString(36).slice(2)}`,
        file,
        name: file.name,
        isImage,
        preview: isImage ? URL.createObjectURL(file) : "",
        status: "uploading" as const,
      };
    });
    if (!entries.length) return;
    if (shared) for (const entry of entries) places.current.set(entry.key, shared.reserve());
    update((prev) => [...prev, ...entries]);
    entries.forEach((entry) => void uploadOne(entry));
  };

  const remove = (key: string) => {
    going.current.get(key)?.abort();
    const gone = current.current.filter((a) => a.key === key);
    gone.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
    update((prev) => prev.filter((a) => a.key !== key));
    shared?.remove(pathsOf(gone));
    setRefused([]);
    setHeldBack(0);
  };

  /** Empty the composer's list, previews and all: a message takes the paths, not the pictures. */
  const clear = () => {
    const gone = current.current;
    gone.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
    update(() => []);
    shared?.remove(pathsOf(gone));
    setRefused([]);
    setHeldBack(0);
  };

  /**
   * Take these out of the list for a message that carries them. Their
   * previews stay alive (unless `keepPreviews` is false): the message shows
   * them until it is accepted (which revokes them), or puts them back if it is
   * refused ([`putBack`]).
   */
  const take = (keys: readonly string[], keepPreviews = true) => {
    const gone = current.current.filter((a) => keys.includes(a.key));
    if (!keepPreviews) gone.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
    update((prev) => prev.filter((a) => !keys.includes(a.key)));
    shared?.remove(pathsOf(gone));
    setRefused([]);
    setHeldBack(0);
  };

  /**
   * Put back what a refused message carried, in front of whatever was added
   * since — under the cap ([`mergeBack`]): the later attachments that no longer
   * fit are dropped, previews and all, and returned so the composer can say so.
   *
   * A shared draft's are other panes' too, and none is this composer's to
   * drop: the room is counted on the set itself, as it is now — what any pane
   * has landed, drawn here yet or not (this composer closed, say), and every
   * upload going up. With no room for the message's own beside them, nothing
   * is put back (`null`): the message stays where it is, every path with it,
   * and the composer says so (`heldBack`). Put back regardless, it used to
   * make one more than a message may carry, or drop another pane's.
   */
  const putBack = (list: readonly ComposerAttachment[], id?: string): ComposerAttachment[] | null => {
    const failed = current.current.filter((a) => a.status === "error").length;
    if (shared && !shared.fits(storedAttachments(list), MAX_ATTACHMENTS - failed)) {
      setHeldBack(list.length, id);
      return null;
    }
    const elsewhere = shared ? shared.count() - shared.ready().length - current.current.filter((a) => a.status === "uploading").length : 0;
    const { kept, dropped } = mergeBack(list, current.current, MAX_ATTACHMENTS - elsewhere);
    dropped.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
    // Put back after this composer closed: into the set, which the pane open now draws by path.
    if (closed.current) list.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
    update(() => kept);
    shared?.remove(pathsOf(dropped));
    shared?.restore(storedAttachments(list));
    setHeldBack(0);
    return dropped;
  };

  const anyUploading = attachments.some((a) => a.status === "uploading");
  useUnsavedState("upload", anyUploading);

  return {
    attachments,
    /** The list as of the last change, which a render may not have drawn yet. */
    latest: () => current.current,
    addFiles,
    remove,
    clear,
    take,
    putBack,
    /** The files the last add had no room for (at most [`MAX_ATTACHMENTS`]). */
    refused,
    heldBack: held?.count ?? 0,
    /** The message held back ([`putBack`]'s `id`): its notice is about it alone. */
    heldBackFor: held?.id,
    anyUploading,
    anyFailed: attachments.some((a) => a.status === "error"),
  };
}

export type ComposerAttachments = ReturnType<typeof useComposerAttachments>;

/** Whether a drag carries files (rather than text or a link being moved about). */
function draggingFiles(e: React.DragEvent): boolean {
  return [...(e.dataTransfer?.types ?? [])].includes("Files");
}

/**
 * The words after a placeholder that say how to send: they follow the user's
 * own send-key preference on desktop, and stay empty on touch-primary devices
 * where keyboard shortcut hints are irrelevant.
 */
export function useSendHint(): string {
  const { t } = useTranslation();
  const coarse = useMediaQuery("(pointer: coarse)", { defaultValue: false, initializeWithValue: false });
  const modifier = useEnterSendsModifier();
  if (coarse) return "";
  return modifier ? t("⌘/Ctrl+Enter to send") : t("Enter to send, Shift+Enter for newline");
}

/** Combine a composer prompt with an optional desktop send-key hint. */
export function withSendHint(prompt: string, hint: string): string {
  return hint ? `${prompt} (${hint})` : prompt;
}

/** One attachment in the strip above the textarea (2C: 52px card, 4px radius, 2px concentric thumbnail). */
function AttachmentThumb({ attachment: a, onRemove }: { attachment: ComposerAttachment; onRemove: () => void }) {
  const { t } = useTranslation();
  const frame = cn(
    a.status === "error" ? "border-danger" : "border-border",
    a.status === "uploading" && "opacity-50",
  );
  const sizeLabel = a.error ?? (a.file ? formatBytes(a.file.size) : "");
  return (
    <span
      data-attachment={a.isImage ? "image" : "file"}
      data-signal={a.status === "error" ? "failed" : undefined}
      title={a.error ?? a.name}
      className={cn(
        "group relative inline-flex h-[52px] max-w-60 shrink-0 items-center rounded-sm border bg-hover p-px pr-1.5 max-md:max-w-[calc(50%-0.25rem)]",
        frame,
      )}
    >
      {a.isImage && a.preview ? (
        <img src={a.preview} alt={a.name} className="size-12 shrink-0 rounded-thumb object-cover" />
      ) : a.isImage && a.path ? (
        // Restored from a draft: the picture is on the device, not in this page.
        <span className="block size-12 shrink-0 overflow-hidden rounded-thumb">
          <HostImage path={a.path} alt={a.name} className="size-full object-cover" />
        </span>
      ) : (
        <FileTextIcon aria-hidden="true" className="mr-0.5 ml-2.5 size-4.5 shrink-0 text-muted" />
      )}
      <span className="flex min-w-0 max-w-40 flex-col gap-0.5 px-2">
        <span className="truncate text-xs font-medium text-fg">{a.name}</span>
        {sizeLabel && (
          <span className={cn("truncate font-mono text-2xs", a.status === "error" ? "text-danger" : "text-faint")}>
            {sizeLabel}
          </span>
        )}
      </span>
      {a.status === "uploading" && (
        <CircleNotchIcon className="mr-1 size-3.5 shrink-0 animate-spin text-muted" />
      )}
      {/* Inline remove button: always reachable by touch and keyboard without covering the thumbnail. */}
      <button
        type="button"
        title={t("remove attachment")}
        aria-label={t("remove {{name}}", { name: a.name })}
        onClick={onRemove}
        className="relative flex size-5.5 shrink-0 cursor-pointer items-center justify-center rounded-sm text-faint opacity-75 transition-all after:absolute after:-inset-1 group-hover:opacity-100 group-focus-within:opacity-100 hover:bg-selected hover:text-fg focus-visible:opacity-100 any-pointer-coarse:opacity-100 any-pointer-coarse:after:-inset-2"
      >
        <XIcon className="size-3" />
      </button>
    </span>
  );
}

/**
 * The composer box: attachments, the message, and one toolbar row — attach and
 * the caller's chips on the left, send on the right.
 *
 * `text` is the caller's: a session keeps it in its draft store, the new
 * session in its own draft. `onText` commits a change; `onTextLive` only
 * mirrors the field while an IME is composing, when anything more (a draft
 * write fanned out to other composers) would abort the composition.
 */
export function ComposerBox({
  tray,
  attachments,
  allowAttach = true,
  allowVoice = true,
  text,
  onText,
  onTextLive = onText,
  disabled = false,
  placeholder,
  placeholderImportant = false,
  onSubmit,
  chips,
  rightChips,
  shrinkLeft = false,
  collapsible = false,
  collapseResetKey,
  collapsedDangerLabel,
  send,
  autoFocus = false,
  enterSends = false,
}: {
  /** Optional outer tray top bar ("where it runs"): wraps the card in the 2C nested tray (`rounded-xl` 8px / `rounded-card` 5px). */
  tray?: ReactNode;
  attachments: ComposerAttachments;
  /** Off for a surface that takes text only — the api chat backend's provider call has no attachment part. */
  allowAttach?: boolean;
  /** The microphone button: a recording, transcribed on the device, goes in at the cursor. */
  allowVoice?: boolean;
  text: string;
  onText: (text: string) => void;
  onTextLive?: (text: string) => void;
  /** Nothing can be typed or attached (a send being settled, a read-only copy). */
  disabled?: boolean;
  placeholder: string;
  /** True when the placeholder conveys blocking/queued/offline/loading state (uses >= 4.5:1 `faint` instead of `dim`). */
  placeholderImportant?: boolean;
  onSubmit: () => void;
  /** Left-side pickers next to attach (agent, model + effort). */
  chips?: ReactNode;
  /** Right-side pickers next to voice & send (permission mode). */
  rightChips?: ReactNode;
  /** Group left-side controls so the model chip truncates first before wrapping right-side controls. */
  shrinkLeft?: boolean;
  /** Collapse to a single-row input bar when idle on mobile viewports (`< 768px`). */
  collapsible?: boolean;
  /** Resets mobile collapse engagement when switching sessions. */
  collapseResetKey?: string;
  /** Icon-only danger-permission safety label kept visible while collapsed (e.g. Turbo). */
  collapsedDangerLabel?: string | null;
  /**
   * The send button; null where the text is a field of a form with a button of
   * its own. Enter is then a newline whatever the preference says, and only
   * ⌘/Ctrl+Enter submits.
   */
  send: {
    disabled: boolean;
    /** The button's name: send, add to queue, send as your answer, start session. */
    label: string;
    /** A spinner instead of the arrow. */
    busy: boolean;
    /** The message will wait in a queue: the queue glyph instead of the arrow. */
    queues?: boolean;
  } | null;
  autoFocus?: boolean;
  /**
   * Enter sends whatever the reader's send-key preference says, and with
   * nothing to send it is left to the field (a newline), as the instant-chat
   * form has always behaved. A session's composer follows the preference
   * instead.
   */
  enterSends?: boolean;
}) {
  const { t } = useTranslation();
  const enterSendsModifier = useEnterSendsModifier();
  const ime = useImeComposition(onText);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const imageInputRef = useRef<HTMLInputElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);
  const canAttach = allowAttach && !disabled;
  const textNow = useRef(text);
  textNow.current = text;
  /** The recording modal, whose controls count as this composer's own. */
  const voiceModalRef = useRef<HTMLDivElement>(null);
  /** Where the cursor goes when the modal hands the focus back: after the transcript. */
  const voiceCaretRef = useRef<number | null>(null);
  /** The field has had the focus since it was built: its cursor is one the reader (or the app) put there. */
  const caretPlacedRef = useRef(false);
  const coarsePointer = () => typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches;
  // A transcript goes in at the cursor (over what is selected), never sent,
  // and only into this composer's own text.
  const voice = useVoiceInput(
    (said, mayFocus) => {
      const field = textareaRef.current;
      const current = field ? field.value : textNow.current;
      // A field never focused has its cursor at the start only by default:
      // the transcript then goes at the end, not before everything.
      const placed = field && (caretPlacedRef.current || field.selectionStart > 0 || field.selectionEnd > 0) ? field : null;
      const at = insertAt(current, placed?.selectionStart ?? current.length, placed?.selectionEnd ?? current.length, said);
      // On a phone the field is not focused while the sheet is still up (the
      // keyboard would come up under it): the text is set, and the focus goes
      // back once the modal has closed. Nor from a pane no longer the current
      // one: focusing would take the pane back.
      const touch = coarsePointer();
      if (field && mayFocus && !touch && typeof document.execCommand === "function" && editableHere(field, voiceModalRef.current)) {
        if (document.activeElement !== field) field.focus({ preventScroll: true });
        // The browser's own edit lands wherever the focus is: only ever this field.
        if (document.activeElement === field) {
          field.setSelectionRange(at.start, at.end);
          // Typed in as the browser's own edit, so that undo takes it back out.
          if (document.execCommand("insertText", false, at.piece) && field.value === at.text) return;
        }
      }
      onText(at.text);
      voiceCaretRef.current = at.caret;
      requestAnimationFrame(() => {
        if (textareaRef.current === field && field?.isConnected && document.activeElement === field) field.setSelectionRange(at.caret, at.caret);
      });
    },
    { enabled: allowVoice, composing: () => ime.isComposing.current },
  );
  // The modal closed: back to the field, on a phone too, with the cursor after
  // what went in (or the selection as it was, when nothing did), so that the
  // next recording goes in there as well. As a transcript goes in: only from
  // the modal itself (or nowhere), never from where the reader has put the
  // focus meanwhile, nor from a pane no longer the current one. Closed by the
  // window crossing the breakpoint, it takes no focus: that was no press.
  const voiceFinalFocus = (): HTMLElement | false => {
    const field = textareaRef.current;
    const caret = voiceCaretRef.current;
    voiceCaretRef.current = null;
    if (!field || !voice.here || resizeCancelNow()?.reason === "resized" || !editableHere(field, voiceModalRef.current)) return false;
    if (caret !== null && caret <= field.value.length) field.setSelectionRange(caret, caret);
    return field;
  };

  const voiceActive =
    allowVoice &&
    (voice.state.kind === "starting" ||
      voice.state.kind === "recording" ||
      voice.state.kind === "transcribing" ||
      voice.explaining);
  const collapse = useComposerCollapse({
    cardRef,
    voiceModalRef,
    collapsible,
    resetKey: collapseResetKey,
    text,
    hasAttachmentsOrNotices:
      attachments.attachments.length > 0 || attachments.heldBack > 0 || attachments.refused.length > 0,
    voiceActive,
    disabled,
  });
  const { collapsed } = collapse;
  useEffect(() => {
    const el = textareaRef.current;
    if (collapsed) {
      cancelAutoGrowTextarea(el);
      if (el) el.style.height = "";
      return;
    }
    autoGrowTextarea(el);
  }, [text, collapsed]);
  // The same words take another number of lines.
  useWidthChange(textareaRef, () => {
    if (!collapsed) autoGrowTextarea(textareaRef.current);
  });
  useEffect(() => () => cancelAutoGrowTextarea(textareaRef.current), []);
  const showVoice = allowVoice && voice.visible;
  const collapsedRightPad =
    collapsedDangerLabel && showVoice ? "pr-[76px]" : collapsedDangerLabel || showVoice ? "pr-11" : "pr-3.5";

  const card = (
    <div
      ref={cardRef}
      data-composer=""
      data-composer-collapsed={collapsed ? "" : undefined}
      onFocusCapture={collapse.onFocusCapture}
      onBlurCapture={collapse.onBlurCapture}
      onPointerDownCapture={collapse.onPointerDownCapture}
      onTouchStartCapture={collapse.onTouchStartCapture}
      className={cn(
        "rounded-card border border-border-card bg-card shadow-card transition-colors focus-within:border-border-strong",
        dragging && "border-fg bg-hover",
      )}
      // Files dropped anywhere on the box are attached, as pasted ones are.
      onDragOver={(e) => {
        if (!canAttach || !draggingFiles(e)) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = "copy";
        setDragging(true);
      }}
      onDragLeave={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setDragging(false);
      }}
      onDrop={(e) => {
        setDragging(false);
        if (!canAttach) return;
        const files = [...(e.dataTransfer?.files ?? [])];
        if (!files.length) return;
        e.preventDefault();
        attachments.addFiles(files);
      }}
    >
      {allowVoice && <VoiceCancelled here={voice.here} />}
      {attachments.attachments.length > 0 && (
        <div
          data-attachments-strip=""
          className="flex max-h-32 flex-wrap items-center gap-2 overflow-y-auto overscroll-contain px-[7px] pt-[7px] max-md:max-h-28"
        >
          {attachments.attachments.map((a) => (
            <AttachmentThumb key={a.key} attachment={a} onRemove={() => attachments.remove(a.key)} />
          ))}
        </div>
      )}
      {attachments.heldBack > 0 && (
        <p data-attachments-held-back="" data-signal="warn" className="px-3.5 pt-2 font-mono text-2xs break-words text-warn-fg">
          {t("the returned message's {{count}} attachments do not fit beside the ones here and going up (at most {{max}}), so it waits in the queue as it was", {
            count: attachments.heldBack,
            max: MAX_ATTACHMENTS,
          })}
        </p>
      )}
      {attachments.refused.length > 0 && (
        <p data-attachments-refused="" data-signal="warn" className="px-3.5 pt-2 font-mono text-2xs break-words text-warn-fg">
          {t("at most {{max}} attachments to a message, so these were not added: {{names}}", {
            max: MAX_ATTACHMENTS,
            names: attachments.refused.join(", "),
          })}
        </p>
      )}
      <div className="relative">
        <textarea
          ref={textareaRef}
          value={text}
          disabled={disabled}
          autoFocus={autoFocus}
          onFocus={() => (caretPlacedRef.current = true)}
          {...ime.props}
          onCompositionEnd={(e) => {
            ime.props.onCompositionEnd(e);
            // A transcript that came back mid-composition goes in now.
            voice.compositionEnded();
          }}
          onChange={(e) =>
            // Mid-composition, only mirror the DOM into state; the draft
            // write (and its fan-out to other mounted composers) waits for
            // compositionend so nothing can abort the IME session.
            ime.isComposing.current ? onTextLive(e.target.value) : onText(e.target.value)
          }
          onPaste={(e) => {
            if (!allowAttach) return;
            const files = [...(e.clipboardData?.files ?? [])];
            if (files.length) {
              e.preventDefault();
              attachments.addFiles(files);
            }
          }}
          onKeyDown={(e) => {
            const modifier = !send || (enterSends ? false : enterSendsModifier);
            // Held down, the chord repeats: one press is one message, and the
            // repeats are not newlines in the field the press emptied either.
            if (e.repeat && isSendChord(e, modifier)) {
              e.preventDefault();
              return;
            }
            if (!isSendKeydown(e, modifier)) return;
            // Nothing to send: the instant-chat form leaves the key to the field
            // (a newline); a session's composer swallows it, as it always has.
            if (enterSends && send?.disabled) return;
            e.preventDefault();
            onSubmit();
          }}
          rows={collapsed ? 1 : 2}
          placeholder={placeholder}
          className={cn(
            "w-full resize-none bg-transparent text-fg focus:outline-none disabled:cursor-not-allowed disabled:text-muted",
            collapsed
              ? cn("block h-[42px] min-h-[42px] max-h-[42px] overflow-hidden whitespace-nowrap py-[9px] pl-3.5 text-base leading-6", collapsedRightPad)
              : "max-h-40 min-h-12 px-4 pt-3 pb-1 text-sm leading-5.5 max-md:px-3.5 max-md:text-base max-md:leading-6 md:max-h-72",
            placeholderImportant ? "placeholder:text-faint" : "placeholder:text-dim",
          )}
        />
        {collapsed && (collapsedDangerLabel || showVoice) && (
          <span className="pointer-events-none absolute inset-y-0 right-[7px] flex items-center gap-0.5">
            {collapsedDangerLabel && <CollapsedDangerBadge label={collapsedDangerLabel} />}
            {showVoice && (
              <span className="pointer-events-auto flex items-center">
                <VoiceControls voice={voice} disabled={disabled} />
              </span>
            )}
          </span>
        )}
      </div>
      {allowVoice && voice.visible && <VoiceNotice voice={voice} />}
      {allowVoice && <VoiceModal voice={voice} finalFocus={voiceFinalFocus} popupRef={voiceModalRef} />}
      {/* Inner card bottom bar: 8px inset from card outer edge (>= 5px card radius), 30px controls. With shrinkLeft (existing sessions), the model chip truncates first while the right group wraps as a unit below ~354px, and left controls wrap individually below 18rem. */}
      <div
        data-composer-bar=""
        hidden={collapsed}
        inert={collapsed}
        className={cn(collapsed ? "hidden" : "flex flex-wrap items-center gap-1 px-[7px] pb-[7px] max-md:gap-0.5")}
      >
        {(() => {
          const leftItems = (
            <>
              {allowAttach && (
                <>
                  <input
                    ref={fileInputRef}
                    type="file"
                    disabled={disabled}
                    multiple
                    className="hidden"
                    onChange={(e) => {
                      if (e.target.files) attachments.addFiles(e.target.files);
                      e.target.value = "";
                    }}
                  />
                  <button
                    type="button"
                    title={t("attach files (or paste into the message box)")}
                    disabled={disabled}
                    onClick={() => fileInputRef.current?.click()}
                    className="flex size-7.5 shrink-0 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors hover:bg-hover hover:text-fg disabled:pointer-events-none disabled:opacity-40"
                  >
                    <PlusIcon className="size-4.5" />
                  </button>
                  {/* Phones only: accept="image/*" with no capture attribute makes
                      the OS offer the camera AND the photo library, where the
                      generic file picker buries both behind a file browser. */}
                  <input
                    ref={imageInputRef}
                    type="file"
                    disabled={disabled}
                    multiple
                    accept="image/*"
                    className="hidden"
                    onChange={(e) => {
                      if (e.target.files) attachments.addFiles(e.target.files);
                      e.target.value = "";
                    }}
                  />
                  <button
                    type="button"
                    title={t("take or choose a photo")}
                    disabled={disabled}
                    onClick={() => imageInputRef.current?.click()}
                    className="flex size-7.5 shrink-0 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors hover:bg-hover hover:text-fg disabled:pointer-events-none disabled:opacity-40 md:hidden"
                  >
                    <CameraIcon className="size-4" />
                  </button>
                </>
              )}
              {chips}
            </>
          );
          if (!shrinkLeft) return leftItems;
          return (
            <div data-composer-bar-left="" className="flex min-w-[min(100%,14rem)] flex-1 items-center gap-1 has-[[data-model-fallback-hint]]:flex-wrap max-md:gap-0.5 md:min-w-[min(100%,15rem)] @max-[18rem]/tray:flex-wrap">
              {leftItems}
            </div>
          );
        })()}
        {/* Permission, voice input and send stay together at the right; wraps cleanly without overlapping left chips. */}
        <span className="ml-auto flex max-w-full shrink-0 items-center gap-1 max-md:gap-0.5">
          {rightChips}
          {!collapsed && showVoice && <VoiceControls voice={voice} disabled={disabled} />}
          {send && (
            <button
              type="button"
              onClick={onSubmit}
              disabled={send.disabled}
              title={send.label}
              aria-label={send.label}
              data-variant="primary"
              className="ml-0.5 flex size-7.5 shrink-0 cursor-pointer items-center justify-center rounded-send bg-fg text-bg transition-colors hover:bg-fg/85 disabled:cursor-default disabled:bg-selected disabled:text-dim"
            >
              {send.busy ? (
                <CircleNotchIcon className="size-4 animate-spin" />
              ) : send.queues ? (
                <ListPlusIcon className="size-4" />
              ) : (
                <ArrowUpIcon className="size-4" />
              )}
            </button>
          )}
        </span>
      </div>
    </div>
  );

  if (!tray) return card;
  return (
    <div className="@container/tray">
      <div
        data-composer-tray=""
        className={cn(
          "has-[[data-composer-tray-top=always]]:rounded-xl has-[[data-composer-tray-top=always]]:border has-[[data-composer-tray-top=always]]:border-border-tray has-[[data-composer-tray-top=always]]:bg-tray has-[[data-composer-tray-top=always]]:px-0.5 has-[[data-composer-tray-top=always]]:pb-0.5",
          "@[40rem]/tray:has-[[data-composer-tray-top]]:rounded-xl @[40rem]/tray:has-[[data-composer-tray-top]]:border @[40rem]/tray:has-[[data-composer-tray-top]]:border-border-tray @[40rem]/tray:has-[[data-composer-tray-top]]:bg-tray @[40rem]/tray:has-[[data-composer-tray-top]]:px-0.5 @[40rem]/tray:has-[[data-composer-tray-top]]:pb-0.5",
        )}
      >
        {tray}
        {card}
      </div>
    </div>
  );
}
