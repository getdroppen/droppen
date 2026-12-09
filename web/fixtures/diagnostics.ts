import type { MockDiagnostic, MockDiagnosticKind } from "./mock-transport";

const MAX_DIAGNOSTICS = 12;

export interface DiagnosticLog {
  record(kind: MockDiagnosticKind, detail: string, message: string): void;
  list(): readonly MockDiagnostic[];
  subscribe(listener: (items: readonly MockDiagnostic[]) => void): () => void;
  clear(): void;
  dispose(): void;
}

/** Bounded diagnostic ring buffer shared by `MockTransport` and `MockHub`. */
export function createDiagnosticLog(startId = 1): DiagnosticLog {
  const items: MockDiagnostic[] = [];
  const listeners = new Set<(items: readonly MockDiagnostic[]) => void>();
  let nextId = startId;

  const emit = () => {
    const snapshot = [...items];
    for (const fn of [...listeners]) fn(snapshot);
  };

  return {
    record(kind, detail, message) {
      console.error(`[droppen-preview][diagnostic:${kind}] ${message}`);
      items.push({ id: nextId++, kind, detail, message, at: new Date().toISOString() });
      if (items.length > MAX_DIAGNOSTICS) {
        items.splice(0, items.length - MAX_DIAGNOSTICS);
      }
      emit();
    },
    list: () => [...items],
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    clear() {
      if (items.length === 0) return;
      items.length = 0;
      emit();
    },
    dispose() {
      listeners.clear();
    },
  };
}
