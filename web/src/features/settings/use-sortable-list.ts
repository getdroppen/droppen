/*
 * Lightweight pointer + keyboard reordering hook for a short single-column list.
 * Zero external dependencies; conforms to the drafting-sheet visual language
 * (0px radius, no drop shadows, 2px solid ink drop indicator).
 *
 * - Pointer drag: starts only from the row's drag handle (`touch-action: none`)
 *   after a 4px drag threshold so clicks and focus remain crisp.
 * - Keyboard: focusing a handle and pressing Space/Enter enters grab mode
 *   (ArrowUp/ArrowDown move, Space/Enter drops, Escape restores the original
 *   order); ArrowUp/ArrowDown while focused on a handle also moves immediately
 *   so either keyboard mental model works seamlessly with assertive live
 *   announcements and preserved focus.
 */
import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type RefObject } from "react";
import { useTranslation } from "react-i18next";

export interface SortableItem {
  id: string;
  label: string;
}

export interface SortDragState {
  draggingId: string;
  fromIndex: number;
  /** Target slot in `[0, items.length]` (inserts before `overIndex`, or at end when `overIndex === items.length`). */
  overIndex: number;
  mode: "pointer" | "keyboard";
}

const DRAG_THRESHOLD_PX = 4;

export function useSortableList({
  items,
  listRef,
  onReorder,
  onSetOrder,
}: {
  items: readonly SortableItem[];
  listRef: RefObject<HTMLElement | null>;
  onReorder: (fromIndex: number, toIndex: number) => string[];
  onSetOrder: (ids: readonly string[]) => void;
}) {
  const { t } = useTranslation();
  const [dragState, setDragState] = useState<SortDragState | null>(null);
  const [announcement, setAnnouncement] = useState("");
  const itemsRef = useRef(items);
  itemsRef.current = items;

  const pointerSessionRef = useRef<{
    id: string;
    label: string;
    fromIndex: number;
    pointerId: number;
    startY: number;
    active: boolean;
    overIndex: number;
  } | null>(null);

  const keyboardInitialOrderRef = useRef<string[] | null>(null);
  const focusAfterMoveRef = useRef<string | null>(null);

  // Preserve keyboard focus on the handle after React reorders the list item.
  useEffect(() => {
    const targetId = focusAfterMoveRef.current;
    if (!targetId) return;
    focusAfterMoveRef.current = null;
    const handle = listRef.current?.querySelector<HTMLElement>(`[data-drag-handle="${targetId}"]`);
    handle?.focus();
  }, [items, listRef]);

  const computeOverIndex = useCallback(
    (clientY: number): number => {
      const list = listRef.current;
      if (!list) return 0;
      const rows = [...list.querySelectorAll<HTMLElement>("[data-account-row]")];
      for (let i = 0; i < rows.length; i++) {
        const rect = rows[i]!.getBoundingClientRect();
        if (clientY < rect.top + rect.height / 2) return i;
      }
      return rows.length;
    },
    [listRef],
  );

  const cancelPointerDrag = useCallback(() => {
    pointerSessionRef.current = null;
    setDragState((prev) => (prev?.mode === "pointer" ? null : prev));
  }, []);

  useEffect(() => {
    const onPointerMove = (event: globalThis.PointerEvent) => {
      const session = pointerSessionRef.current;
      if (!session || event.pointerId !== session.pointerId) return;
      if (!session.active) {
        if (Math.abs(event.clientY - session.startY) < DRAG_THRESHOLD_PX) return;
        session.active = true;
      }
      const overIndex = computeOverIndex(event.clientY);
      session.overIndex = overIndex;
      setDragState({
        draggingId: session.id,
        fromIndex: session.fromIndex,
        overIndex,
        mode: "pointer",
      });
    };

    const onPointerUp = (event: globalThis.PointerEvent) => {
      const session = pointerSessionRef.current;
      if (!session || event.pointerId !== session.pointerId) return;
      pointerSessionRef.current = null;
      if (session.active) {
        const targetIndex =
          session.overIndex > session.fromIndex ? session.overIndex - 1 : session.overIndex;
        if (targetIndex !== session.fromIndex) {
          onReorder(session.fromIndex, targetIndex);
          setAnnouncement(
            t("Moved {{label}} to position {{position}} of {{total}}", {
              label: session.label,
              position: targetIndex + 1,
              total: itemsRef.current.length,
            }),
          );
        }
      }
      setDragState((prev) => (prev?.mode === "pointer" ? null : prev));
    };

    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && pointerSessionRef.current) {
        cancelPointerDrag();
        setAnnouncement(t("Reordering cancelled"));
      }
    };

    window.addEventListener("pointermove", onPointerMove);
    window.addEventListener("pointerup", onPointerUp);
    window.addEventListener("pointercancel", cancelPointerDrag);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", onPointerUp);
      window.removeEventListener("pointercancel", cancelPointerDrag);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [computeOverIndex, cancelPointerDrag, onReorder, t]);

  const startPointerDrag = useCallback(
    (id: string, label: string, index: number) => (event: PointerEvent<HTMLButtonElement>) => {
      if (event.button !== 0 || itemsRef.current.length <= 1) return;
      // Exit any keyboard grab before starting a pointer drag.
      keyboardInitialOrderRef.current = null;
      try {
        event.currentTarget.setPointerCapture?.(event.pointerId);
      } catch {
        // Synthetic or unsupported pointer capture.
      }
      pointerSessionRef.current = {
        id,
        label,
        fromIndex: index,
        pointerId: event.pointerId,
        startY: event.clientY,
        active: false,
        overIndex: index,
      };
    },
    [],
  );

  const onHandleKeyDown = useCallback(
    (id: string, label: string, index: number) => (event: KeyboardEvent<HTMLButtonElement>) => {
      const total = itemsRef.current.length;
      if (total <= 1) return;
      const grabbed = dragState?.mode === "keyboard" && dragState.draggingId === id;

      if (event.key === " " || event.key === "Enter") {
        event.preventDefault();
        if (grabbed) {
          keyboardInitialOrderRef.current = null;
          setDragState(null);
          setAnnouncement(
            t("Dropped {{label}} at position {{position}} of {{total}}", {
              label,
              position: index + 1,
              total,
            }),
          );
        } else {
          keyboardInitialOrderRef.current = itemsRef.current.map((item) => item.id);
          setDragState({ draggingId: id, fromIndex: index, overIndex: index, mode: "keyboard" });
          setAnnouncement(
            t("Grabbed {{label}}, position {{position}} of {{total}}. Use arrow keys to move, Space or Enter to drop, Escape to cancel.", {
              label,
              position: index + 1,
              total,
            }),
          );
        }
        return;
      }

      if (event.key === "Escape" && grabbed) {
        event.preventDefault();
        const original = keyboardInitialOrderRef.current;
        keyboardInitialOrderRef.current = null;
        setDragState(null);
        if (original) {
          focusAfterMoveRef.current = id;
          onSetOrder(original);
        }
        setAnnouncement(t("Reordering cancelled"));
        return;
      }

      if (event.key === "ArrowUp" || event.key === "ArrowDown") {
        const delta = event.key === "ArrowUp" ? -1 : 1;
        const target = Math.max(0, Math.min(total - 1, index + delta));
        event.preventDefault();
        if (target === index) return;
        focusAfterMoveRef.current = id;
        onReorder(index, target);
        if (grabbed) {
          setDragState({ draggingId: id, fromIndex: target, overIndex: target, mode: "keyboard" });
        }
        setAnnouncement(
          t("Moved {{label}} to position {{position}} of {{total}}", {
            label,
            position: target + 1,
            total,
          }),
        );
      }
    },
    [dragState, onReorder, onSetOrder, t],
  );

  const onHandleBlur = useCallback(
    (id: string) => () => {
      // Do not drop if focus is transiently shifting during a move of this same handle.
      if (focusAfterMoveRef.current === id) return;
      if (dragState?.mode === "keyboard" && dragState.draggingId === id) {
        keyboardInitialOrderRef.current = null;
        setDragState(null);
      }
    },
    [dragState],
  );

  const announceMove = useCallback(
    (label: string, position: number, total: number) => {
      setAnnouncement(t("Moved {{label}} to position {{position}} of {{total}}", { label, position, total }));
    },
    [t],
  );

  return {
    dragState,
    announcement,
    announceMove,
    startPointerDrag,
    onHandleKeyDown,
    onHandleBlur,
  };
}
