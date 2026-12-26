import { CaretDoubleLeftIcon, CaretDoubleRightIcon } from "@phosphor-icons/react";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";
import { safeLocalStorage } from "@/lib/storage";

const PanelCollapseContext = createContext<{ toggle: () => void } | null>(null);

const WIDTH_MIN = 200;
const WIDTH_MAX = 600;
const WIDTH_DEFAULT = 304; // matches the old fixed w-76

function loadWidth(key: string | undefined): number {
  if (!key) return WIDTH_DEFAULT;
  try {
    const raw = Number(safeLocalStorage()?.getItem(`rh.panel.width.${key}`));
    return Number.isFinite(raw) && raw >= WIDTH_MIN && raw <= WIDTH_MAX ? raw : WIDTH_DEFAULT;
  } catch {
    return WIDTH_DEFAULT;
  }
}

export function Panel({
  className,
  children,
  collapseKey,
}: {
  className?: string;
  children: React.ReactNode;
  collapseKey?: string;
}) {
  const { t } = useTranslation();
  const [collapsed, setCollapsed] = useState(() => {
    if (!collapseKey) return false;
    try {
      return safeLocalStorage()?.getItem(`rh.panel.${collapseKey}`) === "1";
    } catch {
      return false;
    }
  });
  const [width, setWidth] = useState(() => loadWidth(collapseKey));
  const resizeRafRef = useRef<number | null>(null);
  const dragCleanupRef = useRef<(() => void) | null>(null);
  useEffect(
    () => () => {
      dragCleanupRef.current?.();
      if (resizeRafRef.current !== null) {
        cancelAnimationFrame(resizeRafRef.current);
        resizeRafRef.current = null;
      }
    },
    [],
  );
  const toggle = useCallback(() => {
    setCollapsed((prev) => {
      const next = !prev;
      try {
        safeLocalStorage()?.setItem(`rh.panel.${collapseKey}`, next ? "1" : "0");
      } catch {
        // storage unavailable
      }
      return next;
    });
  }, [collapseKey]);

  const collapseValue = useMemo(() => (collapseKey ? { toggle } : null), [collapseKey, toggle]);

  const startResize = (e: React.PointerEvent<HTMLDivElement>) => {
    e.preventDefault();
    dragCleanupRef.current?.();
    const target = e.currentTarget;
    const startX = e.clientX;
    const startWidth = width;
    let latest = startWidth;
    try {
      target.setPointerCapture(e.pointerId);
    } catch {
      // synthetic or stale pointer: dragging still works via listeners
    }
    const onMove = (ev: PointerEvent) => {
      latest = Math.min(WIDTH_MAX, Math.max(WIDTH_MIN, startWidth + (ev.clientX - startX)));
      if (resizeRafRef.current !== null) return;
      resizeRafRef.current = requestAnimationFrame(() => {
        resizeRafRef.current = null;
        setWidth(latest);
      });
    };
    const detach = () => {
      target.removeEventListener("pointermove", onMove);
      target.removeEventListener("pointerup", onEnd);
      target.removeEventListener("pointercancel", onEnd);
      target.removeEventListener("lostpointercapture", onEnd);
      if (resizeRafRef.current !== null) {
        cancelAnimationFrame(resizeRafRef.current);
        resizeRafRef.current = null;
      }
      if (dragCleanupRef.current === detach) dragCleanupRef.current = null;
    };
    let done = false;
    const onEnd = () => {
      if (done) return;
      done = true;
      detach();
      setWidth(latest);
      try {
        if (collapseKey) safeLocalStorage()?.setItem(`rh.panel.width.${collapseKey}`, String(latest));
      } catch {
        // storage unavailable: width still applies for this page
      }
    };
    dragCleanupRef.current = detach;
    target.addEventListener("pointermove", onMove);
    target.addEventListener("pointerup", onEnd);
    target.addEventListener("pointercancel", onEnd);
    target.addEventListener("lostpointercapture", onEnd);
  };

  const isCollapsed = !!collapseKey && collapsed;
  const resizable = !!collapseKey;

  // One stable DOM tree: collapsing only flips css classes, so the (large)
  // panel content never unmounts and the toggle is instant. Phones ignore
  // the collapsed state entirely.
  return (
    <PanelCollapseContext.Provider value={collapseValue}>
      {/* The rail and a list panel are the app's own layer (`app`): no line
          between them or along the panel's edge, the canvas beside them is a
          surface of its own (docs/ui-spec.md §1). */}
      {isCollapsed && (
        <aside
          data-panel-collapsed={collapseKey}
          className="hidden w-7 shrink-0 flex-col items-center bg-app pt-3.5 pb-1.5 md:flex"
        >
          <button
            type="button"
            title={t("expand panel")}
            onClick={toggle}
            className="flex size-5 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg"
          >
            <CaretDoubleRightIcon className="size-3.5" />
          </button>
          <span
            data-label="" className="label-caps mt-2 text-2xs text-faint"
            style={{ writingMode: "vertical-rl" }}
          >
            {collapseKey}
          </span>
        </aside>
      )}
      <aside
        className={cn(
          // Its header lines up with the canvas's, 8px down.
          "relative flex shrink-0 flex-col bg-app max-md:w-full md:pt-2",
          resizable ? "md:w-[var(--panel-w)]" : "md:w-76",
          isCollapsed && "md:hidden",
          className,
        )}
        style={resizable ? { ["--panel-w" as string]: `${width}px` } : undefined}
      >
        {children}
        {/* The grip sits in the gap beside the canvas, as tall as the canvas. */}
        {resizable && (
          <div
            onPointerDown={startResize}
            title={t("drag to resize")}
            className="absolute inset-y-2 -right-[6.5px] z-10 hidden w-[5px] cursor-col-resize hover:bg-fg/30 active:bg-fg/60 md:block"
          />
        )}
      </aside>
    </PanelCollapseContext.Provider>
  );
}

export function PanelHeader({ title, extra }: { title: string; extra?: React.ReactNode }) {
  const { t } = useTranslation();
  const collapse = useContext(PanelCollapseContext);
  return (
    <div className="flex h-8 shrink-0 items-center justify-between gap-2 px-2.5">
      <span className="flex min-w-0 items-center gap-1">
        {collapse && (
          <button
            type="button"
            title={t("collapse panel")}
            onClick={collapse.toggle}
            className="flex size-5 shrink-0 items-center justify-center rounded-sm text-faint hover:bg-hover hover:text-fg max-md:hidden"
          >
            <CaretDoubleLeftIcon className="size-3.5" />
          </button>
        )}
        <span className="truncate text-xs font-semibold text-fg">{title}</span>
      </span>
      {extra}
    </div>
  );
}

/**
 * The canvas a view draws on, floating over the shell on desktop: 8px in from
 * the window, the rail, a list panel and the panes beside it, with its own
 * corner, a 1px ring and the faintest shadow (docs/ui-spec.md §1, §4). A phone
 * shows one view at a time, edge to edge, as before. The margin is the
 * caller's: a flex item takes `md:m-2`, a layer fills a padded frame.
 */
export const CANVAS = "md:overflow-hidden md:rounded-lg md:bg-bg md:shadow-panel md:ring-1 md:ring-border-strong";

export function Content({ className, children }: { className?: string; children: React.ReactNode }) {
  return (
    <main data-canvas="" className={cn("flex min-w-0 flex-1 flex-col md:m-2", CANVAS, className)}>
      {children}
    </main>
  );
}
