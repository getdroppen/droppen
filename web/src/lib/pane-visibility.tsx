/*
 * Visibility for keep-alive screens, covered routes, and background browser tabs.
 *
 * Keep-alive screens (`ScreenFrames`) stay mounted in the DOM via `display: none`
 * so terminals and scroll positions survive switches, while the routed view
 * underneath stays mounted behind active screens/apps. Subtrees read
 * {@link usePaneVisible} to pause periodic UI timers and websocket-driven
 * React renders while hidden, then catch up in a single commit when shown again.
 * Components that control `display: none` themselves (such as terminals) read
 * {@link usePaneTreeVisible} so backgrounding the browser tab never toggles
 * their DOM display or drops keyboard focus.
 */
import { createContext, useContext, useSyncExternalStore, type ReactNode } from "react";

const PaneVisibilityContext = createContext(true);

const docListeners = new Set<() => void>();

function onVisibilityChange(): void {
  for (const listener of [...docListeners]) listener();
}

function subscribeDocumentVisible(onChange: () => void): () => void {
  if (typeof document === "undefined") return () => undefined;
  if (docListeners.size === 0) {
    document.addEventListener("visibilitychange", onVisibilityChange);
  }
  docListeners.add(onChange);
  return () => {
    docListeners.delete(onChange);
    if (docListeners.size === 0) {
      document.removeEventListener("visibilitychange", onVisibilityChange);
    }
  };
}

function getDocumentVisible(): boolean {
  if (typeof document === "undefined") return true;
  return document.visibilityState !== "hidden";
}

const serverVisible = () => true;

/** Whether the browser tab itself is visible (always `true` outside a browser). */
export function useDocumentVisible(): boolean {
  return useSyncExternalStore(subscribeDocumentVisible, getDocumentVisible, serverVisible);
}

/**
 * Mark whether this subtree is currently shown on screen. Nested providers
 * combine with their parent so a hidden screen stays hidden inside any split.
 */
export function PaneVisibilityProvider({
  visible,
  children,
}: {
  visible: boolean;
  children: ReactNode;
}) {
  const parentVisible = useContext(PaneVisibilityContext);
  return (
    <PaneVisibilityContext.Provider value={parentVisible && visible}>
      {children}
    </PaneVisibilityContext.Provider>
  );
}

/**
 * Whether this pane's screen/route subtree is shown (ignoring browser tab
 * visibility). Use for DOM visibility props like `<XtermPane visible>` so
 * switching browser tabs does not hide the element or steal focus.
 */
export function usePaneTreeVisible(): boolean {
  return useContext(PaneVisibilityContext);
}

/** Whether this pane's screen/route is shown AND the browser tab is visible. */
export function usePaneVisible(): boolean {
  const treeVisible = useContext(PaneVisibilityContext);
  const documentVisible = useDocumentVisible();
  return treeVisible && documentVisible;
}
