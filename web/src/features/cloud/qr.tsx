import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowsClockwiseIcon, CameraIcon, CircleNotchIcon, HashIcon } from "@phosphor-icons/react";
import { cn } from "@/lib/cn";
import { Note, primary, quiet, secondary } from "./ui";

/*
 * QR codes for pairing a device (`lib/hub/pairing.ts`): drawing the new
 * device's offer, and reading it with the camera on the existing one. Both
 * libraries load only when a pairing screen needs them.
 *
 * - Drawing: `qrcode-generator`, alphanumeric mode (the offer is `RHP1-` and
 *   upper-case base32, all in the QR alphanumeric set), drawn as one SVG path,
 *   dark on light whatever the theme so every camera reads it.
 * - Reading: the browser's `BarcodeDetector` where it has one, else `jsqr` on
 *   frames drawn into a canvas.
 */

/** The SVG path of a QR module matrix, one unit square per dark module, offset by the quiet zone. */
export function qrPath(size: number, isDark: (row: number, col: number) => boolean, quiet = 4): string {
  let d = "";
  for (let r = 0; r < size; r++) {
    for (let c = 0; c < size; c++) if (isDark(r, c)) d += `M${c + quiet} ${r + quiet}h1v1h-1z`;
  }
  return d;
}

/** The modules of `text` as a QR code (medium error correction). */
export async function qrModules(text: string): Promise<{ size: number; path: string }> {
  const { default: qrcode } = await import("qrcode-generator");
  const qr = qrcode(0, "M");
  qr.addData(text, /^[0-9A-Z $%*+\-./:]*$/.test(text) ? "Alphanumeric" : "Byte");
  qr.make();
  const size = qr.getModuleCount();
  return { size, path: qrPath(size, (r, c) => qr.isDark(r, c)) };
}

export function QrCode({
  text,
  label,
  testId = "pairing-qr",
  className,
}: {
  text: string;
  label: string;
  testId?: string;
  className?: string;
}) {
  const [qr, setQr] = useState<{ size: number; path: string } | null>(null);
  useEffect(() => {
    let live = true;
    void qrModules(text).then((m) => live && setQr(m));
    return () => {
      live = false;
    };
  }, [text]);
  if (!qr) {
    return (
      <div className={cn("flex aspect-square w-full max-w-64 items-center justify-center self-center rounded-md border border-border", className)}>
        <CircleNotchIcon className="size-4 animate-spin text-faint" />
      </div>
    );
  }
  const n = qr.size + 8;
  return (
    <svg
      role="img"
      aria-label={label}
      data-testid={testId}
      viewBox={`0 0 ${n} ${n}`}
      shapeRendering="crispEdges"
      className={cn("aspect-square w-full max-w-64 self-center rounded-md border border-border", className)}
    >
      <rect width={n} height={n} fill="#fff" />
      <path d={qr.path} fill="#000" />
    </svg>
  );
}

interface Detector {
  detect(source: CanvasImageSource): Promise<{ rawValue: string }[]>;
}

type DetectorCtor = { new (opts: { formats: string[] }): Detector; getSupportedFormats?: () => Promise<string[]> };

/** The browser's own QR reader, if it has one. */
async function nativeDetector(): Promise<Detector | null> {
  const Ctor = (globalThis as { BarcodeDetector?: DetectorCtor }).BarcodeDetector;
  if (!Ctor) return null;
  try {
    const formats = (await Ctor.getSupportedFormats?.()) ?? ["qr_code"];
    return formats.includes("qr_code") ? new Ctor({ formats: ["qr_code"] }) : null;
  } catch {
    return null;
  }
}

/** A reader for one video frame: native, or `jsqr` over a canvas. */
async function frameReader(): Promise<(video: HTMLVideoElement) => Promise<string | null>> {
  const native = await nativeDetector();
  if (native) {
    return async (video) => (await native.detect(video))[0]?.rawValue ?? null;
  }
  // A CommonJS bundle: its function is the default export, or that export's own `default`.
  const mod = (await import("jsqr")) as { default: unknown };
  type Decode = typeof import("jsqr").default;
  const jsQR = (typeof mod.default === "function" ? mod.default : (mod.default as { default: Decode }).default) as Decode;
  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  return async (video) => {
    if (!ctx || !video.videoWidth) return null;
    // A frame at most 640 wide: plenty for a code held up to the camera.
    const scale = Math.min(1, 640 / video.videoWidth);
    canvas.width = Math.round(video.videoWidth * scale);
    canvas.height = Math.round(video.videoHeight * scale);
    ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
    const image = ctx.getImageData(0, 0, canvas.width, canvas.height);
    return jsQR(image.data, image.width, image.height, { inversionAttempts: "dontInvert" })?.data ?? null;
  };
}

/** Why the camera is not on: none here, not allowed, held by something else, or not to be had for a reason with no words of its own. */
export type CameraTrouble = "none" | "denied" | "busy" | "unsupported" | "failed";

/** What a refused `getUserMedia` (or a browser without it) means, by the error's name (its message is the browser's own, in no reader's language). */
export function cameraTrouble(error: unknown): CameraTrouble {
  const name = error && typeof error === "object" ? (error as { name?: unknown }).name : undefined;
  switch (name) {
    // (The second names are older browsers' and WebViews'.)
    case "NotFoundError":
    case "DevicesNotFoundError":
    case "OverconstrainedError":
      return "none";
    case "NotAllowedError":
    case "PermissionDeniedError":
    case "SecurityError":
      return "denied";
    case "NotReadableError":
    case "TrackStartError":
    case "AbortError":
      return "busy";
    case "NotSupportedError":
      return "unsupported";
    default:
      return "failed";
  }
}

/** The camera could not be used: why, in words, and the way on — the code the new device shows, or the camera again where that can help. */
function CameraOff({ trouble, onEnterCode, onRetry }: { trouble: CameraTrouble; onEnterCode?: () => void; onRetry: () => void }) {
  const { t } = useTranslation();
  const words: Record<CameraTrouble, { title: string; why: string }> = {
    none: { title: t("no camera found"), why: t("This device has no camera this page can use.") },
    denied: { title: t("the camera is not allowed"), why: t("This browser does not let this page use the camera. Allow the camera for this site in the browser's settings, then try again.") },
    busy: { title: t("the camera did not start"), why: t("Another app may be using it. Close that app, then try again.") },
    unsupported: { title: t("no camera found"), why: t("This browser cannot use a camera on this page.") },
    failed: { title: t("the camera did not start"), why: t("Something kept the camera from starting.") },
  };
  const { title, why } = words[trouble];
  const again = trouble !== "none" && trouble !== "unsupported";
  return (
    <Note tone="warn">
      <div data-testid="camera-off" data-trouble={trouble} className="flex flex-col gap-2">
        {/* The words alone are read out: the buttons are found as any are. */}
        <div role="alert" className="flex flex-col gap-2">
          <span data-signal="warn" className="font-mono text-xs text-warn-fg">
            {title}
          </span>
          <p className="text-xs leading-5 text-muted">{why}</p>
          {onEnterCode && <p className="text-xs leading-5 text-muted">{t("You can type a code instead: on the new device, choose “8-digit code”, then type it here.")}</p>}
        </div>
        <div className="flex flex-wrap gap-2">
          {onEnterCode && (
            <button type="button" data-variant="primary" data-testid="camera-enter-code" className={cn(primary, "max-md:min-h-11")} onClick={onEnterCode}>
              <HashIcon className="size-3.5" />
              {t("enter the 8-digit code")}
            </button>
          )}
          {again && (
            <button type="button" data-testid="camera-retry" className={cn(quiet, "max-md:min-h-11")} onClick={onRetry}>
              <ArrowsClockwiseIcon className="size-3.5" />
              {t("try again")}
            </button>
          )}
        </div>
      </div>
    </Note>
  );
}

/**
 * The camera, until it sees a QR code whose text `accept` takes: then the
 * camera goes off (whatever the text turns out to be) and "scan again"
 * turns it back on — and tells `onAgain`, for the page to put away what it
 * said about the last code. Where there is no camera, or none allowed, it
 * says so and leads on to the code (`onEnterCode`).
 */
export function QrScanner({
  onText,
  accept,
  onAgain,
  onEnterCode,
}: {
  onText: (text: string) => void;
  accept: (text: string) => boolean;
  onAgain?: () => void;
  onEnterCode?: () => void;
}) {
  const { t } = useTranslation();
  const video = useRef<HTMLVideoElement>(null);
  const [trouble, setTrouble] = useState<CameraTrouble | null>(null);
  const [read, setRead] = useState(false);
  // Bumped by "try again": the camera asked for afresh.
  const [attempt, setAttempt] = useState(0);
  const onTextRef = useRef(onText);
  const acceptRef = useRef(accept);
  onTextRef.current = onText;
  acceptRef.current = accept;
  useEffect(() => {
    if (read) return;
    let stream: MediaStream | null = null;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const stopTracks = (s: MediaStream | null) => {
      for (const track of s?.getTracks() ?? []) track.stop();
    };
    const stop = () => {
      stopped = true;
      if (timer) clearTimeout(timer);
      stopTracks(stream);
      stream = null;
    };
    void (async () => {
      try {
        if (!navigator.mediaDevices?.getUserMedia) return setTrouble("unsupported");
        const acquired = await navigator.mediaDevices.getUserMedia({ video: { facingMode: "environment" }, audio: false });
        if (stopped) {
          stopTracks(acquired);
          return;
        }
        stream = acquired;
        const el = video.current;
        if (!el) {
          stopTracks(stream);
          stream = null;
          return;
        }
        el.srcObject = stream;
        await el.play().catch(() => undefined);
        if (stopped) return;
        const reader = await frameReader();
        if (stopped) return;
        const scan = async () => {
          if (stopped) return;
          try {
            const text = await reader(el);
            if (!stopped && text && acceptRef.current(text)) {
              // Read: the camera goes off at once, not once the page moves on.
              stop();
              setRead(true);
              onTextRef.current(text);
              return;
            }
          } catch {
            // a frame it could not read
          }
          if (!stopped) timer = setTimeout(() => void scan(), 200);
        };
        void scan();
      } catch (err) {
        if (stopped) return;
        stop();
        // The browser's own words are for a report, not for the reader.
        console.warn("qr: the camera did not start:", err);
        setTrouble(cameraTrouble(err));
      }
    })();
    return stop;
    // Once per look: "scan again" and "try again" are new ones.
  }, [read, attempt]);
  if (read) {
    return (
      <button
        type="button"
        data-testid="qr-scan-again"
        className={secondary}
        onClick={() => {
          setRead(false);
          onAgain?.();
        }}
      >
        <CameraIcon className="size-3.5" />
        {t("scan again")}
      </button>
    );
  }
  if (trouble) {
    return (
      <CameraOff
        trouble={trouble}
        onEnterCode={onEnterCode}
        onRetry={() => {
          setTrouble(null);
          setAttempt((n) => n + 1);
        }}
      />
    );
  }
  return (
    <div className="flex flex-col gap-2">
      <video ref={video} muted playsInline className="aspect-square w-full max-w-64 self-center rounded-md border border-border bg-black object-cover" />
      <p className="text-center text-2xs text-faint">{t("point the camera at the QR code on the new device")}</p>
    </div>
  );
}
