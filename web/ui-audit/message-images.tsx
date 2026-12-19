/*
 * Synthetic transcript image-thumbnail fixture (`?fixture=message-images`):
 * exercises user-message images, tool-result images, Markdown images, and
 * delivery-preview thumbnails with extreme aspect ratios (wide 826x179,
 * near-square 1514x1292, tall 300x1400), plus loading and failed states.
 *
 * 100% synthetic canvas-generated PNG blobs over a tunneled mock transport.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { ICON_CONTEXT } from "@/lib/icon";
import { DeliveryPreviews } from "@/features/sessions/delivery-preview-view";
import type { DeliveryPreview } from "@/features/sessions/delivery-preview";
import { ToolLine } from "@/features/sessions/tool-line";
import {
  InBubbleContext,
  LiveContext,
  PairingContext,
  StepNumberContext,
  type TranscriptItem,
} from "@/features/sessions/transcript-context";
import { pairToolResults } from "@/features/sessions/transcript-groups";
import { ItemBlock } from "@/features/sessions/transcript-rows";
import { createTranscriptItem } from "../fixtures/datasets/sessions";
import { mountMockMachine, renderAuditApp } from "./harness";

const BASE_MS = Date.UTC(2026, 10, 15, 10, 0, 0);
const at = (minutes: number) => new Date(BASE_MS + minutes * 60_000).toISOString();

interface SyntheticSpec {
  readonly path: string;
  readonly width: number;
  readonly height: number;
  readonly bg: string;
  readonly grid: string;
  readonly accent: string;
  readonly label: string;
}

const SPECS: readonly SyntheticSpec[] = [
  {
    path: "/tmp/synthetic-wide-826x179.png",
    width: 826,
    height: 179,
    bg: "#dbeafe",
    grid: "#93c5fd",
    accent: "#1e3a8a",
    label: "826 x 179",
  },
  {
    path: "/tmp/synthetic-square-1514x1292.png",
    width: 1514,
    height: 1292,
    bg: "#dcfce7",
    grid: "#86efac",
    accent: "#14532d",
    label: "1514 x 1292",
  },
  {
    path: "/tmp/synthetic-tall-300x1400.png",
    width: 300,
    height: 1400,
    bg: "#fef3c7",
    grid: "#fcd34d",
    accent: "#78350f",
    label: "300 x 1400",
  },
];

const PENDING_PATH = "/tmp/synthetic-pending.png";
const MISSING_PATH = "/tmp/synthetic-missing.png";

async function renderSyntheticPng(spec: SyntheticSpec): Promise<Blob> {
  const canvas = document.createElement("canvas");
  canvas.width = spec.width;
  canvas.height = spec.height;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("2d canvas unavailable");

  ctx.fillStyle = spec.bg;
  ctx.fillRect(0, 0, spec.width, spec.height);

  const step = Math.max(24, Math.round(Math.min(spec.width, spec.height) / 6));
  ctx.strokeStyle = spec.grid;
  ctx.lineWidth = Math.max(2, Math.round(step / 16));
  for (let x = step; x < spec.width; x += step) {
    ctx.beginPath();
    ctx.moveTo(x, 0);
    ctx.lineTo(x, spec.height);
    ctx.stroke();
  }
  for (let y = step; y < spec.height; y += step) {
    ctx.beginPath();
    ctx.moveTo(0, y);
    ctx.lineTo(spec.width, y);
    ctx.stroke();
  }

  const inset = Math.max(6, Math.round(Math.min(spec.width, spec.height) * 0.04));
  ctx.strokeStyle = spec.accent;
  ctx.lineWidth = Math.max(4, Math.round(inset * 0.6));
  ctx.strokeRect(inset, inset, spec.width - inset * 2, spec.height - inset * 2);

  const safeWidth = Math.max(40, spec.width - inset * 4);
  let fontSize = Math.max(24, Math.min(72, Math.round(Math.min(spec.width, spec.height) * 0.22)));
  ctx.font = `700 ${fontSize}px monospace`;
  const measured = ctx.measureText(spec.label).width;
  if (measured > safeWidth) {
    fontSize = Math.max(16, Math.floor(fontSize * (safeWidth / measured)));
    ctx.font = `700 ${fontSize}px monospace`;
  }
  ctx.fillStyle = spec.accent;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(spec.label, spec.width / 2, spec.height / 2, safeWidth);

  const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  if (!blob) throw new Error(`failed to encode ${spec.path}`);
  return blob;
}

const msg = (text: string, images: string[], minutes: number): TranscriptItem =>
  createTranscriptItem({ role: "user", kind: "text", text, images, timestamp: at(minutes) });

const TWO_MIXED = msg(
  "Attached a wide strip and a near-square capture.",
  [SPECS[0]!.path, SPECS[1]!.path],
  1,
);

const SINGLE_WIDE = msg("Single wide strip.", [SPECS[0]!.path], 2);

const SINGLE_TALL = msg("Single tall capture.", [SPECS[2]!.path], 3);

const THREE_MIXED = msg(
  "Three mixed aspect ratios in one message.",
  [SPECS[0]!.path, SPECS[1]!.path, SPECS[2]!.path],
  4,
);

const FAILED_AND_PENDING = msg(
  "Missing image, loading placeholder, and a loaded image.",
  [MISSING_PATH, PENDING_PATH, SPECS[1]!.path],
  5,
);

const TOOL_CALL = createTranscriptItem({
  kind: "tool_use",
  toolName: "Read",
  toolUseId: "img-call-1",
  text: "synthetic captures",
  timestamp: at(6),
});

const TOOL_RESULT = createTranscriptItem({
  role: "user",
  kind: "tool_result",
  resultOf: "img-call-1",
  text: "[2 images]",
  images: [SPECS[0]!.path, SPECS[1]!.path],
  timestamp: at(7),
});

const LONG_MARKDOWN_CAPTION =
  "Wide synthetic capture with a long caption past 384px that fits inside the desktop paragraph";

const MARKDOWN_MESSAGE = createTranscriptItem({
  role: "assistant",
  kind: "text",
  text: `Inline markdown captures:\n\n![${LONG_MARKDOWN_CAPTION}](${SPECS[0]!.path})\n\n![Square sample](${SPECS[1]!.path})`,
  model: "claude-opus-5",
  timestamp: at(8),
});

const DELIVERY_MESSAGES: readonly DeliveryPreview[] = [
  {
    id: "deliv-1",
    text: "Queued message with three loaded thumbnails.",
    truncated: false,
    attachments: 3,
    sending: false,
    receipt: null,
    resend: {
      text: "Queued message with three loaded thumbnails.",
      images: [SPECS[0]!.path, SPECS[1]!.path, SPECS[2]!.path],
      files: [],
    },
  },
  {
    id: "deliv-2",
    text: "Queued message with mixed pending and loaded thumbnails.",
    truncated: false,
    attachments: 2,
    sending: false,
    receipt: null,
    resend: {
      text: "Queued message with mixed pending and loaded thumbnails.",
      images: [PENDING_PATH, SPECS[1]!.path],
      files: [],
    },
  },
];

const EMPTY_PAIRING = pairToolResults([]);

function MessageImagesFixture() {
  return (
    <IconContext.Provider value={ICON_CONTEXT}>
      <PairingContext.Provider value={EMPTY_PAIRING}>
        <InBubbleContext.Provider value={false}>
          <LiveContext.Provider value={false}>
            <div data-fixture-root="" className="w-full bg-bg py-4">
              <section data-audit-row="two-mixed" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Two mixed images (826x179 + 1514x1292)</div>
                <div className="border-t border-border">
                  <ItemBlock item={TWO_MIXED} />
                </div>
              </section>

              <section data-audit-row="single-wide" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Single wide image (826x179)</div>
                <div className="border-t border-border">
                  <ItemBlock item={SINGLE_WIDE} />
                </div>
              </section>

              <section data-audit-row="single-tall" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Single tall image (300x1400)</div>
                <div className="border-t border-border">
                  <ItemBlock item={SINGLE_TALL} />
                </div>
              </section>

              <section data-audit-row="three-mixed" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Three mixed images (826x179 + 1514x1292 + 300x1400)</div>
                <div className="border-t border-border">
                  <ItemBlock item={THREE_MIXED} />
                </div>
              </section>

              <section data-audit-row="failed-and-pending" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Failed + pending + loaded images</div>
                <div className="border-t border-border">
                  <ItemBlock item={FAILED_AND_PENDING} />
                </div>
              </section>

              <section data-audit-row="tool-result-images" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Tool result images (826x179 + 1514x1292)</div>
                <div className="border-t border-border">
                  <StepNumberContext.Provider value={null}>
                    <ToolLine item={TOOL_CALL} result={TOOL_RESULT} defaultOpen />
                  </StepNumberContext.Provider>
                </div>
              </section>

              <section data-audit-row="markdown-images" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Markdown images (with captions)</div>
                <div className="border-t border-border">
                  <ItemBlock item={MARKDOWN_MESSAGE} />
                </div>
              </section>

              <section data-audit-row="delivery-preview">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Delivery preview thumbnails (loaded + mixed pending)</div>
                <div className="border-t border-border">
                  <DeliveryPreviews messages={DELIVERY_MESSAGES} className="border-b border-border px-3 py-2" />
                </div>
              </section>
            </div>
          </LiveContext.Provider>
        </InBubbleContext.Provider>
      </PairingContext.Provider>
    </IconContext.Provider>
  );
}

const AUDIT_MACHINE = "audit-images";

export async function mountMessageImages(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const blobs = new Map<string, Blob>();
  for (const spec of SPECS) {
    blobs.set(spec.path, await renderSyntheticPng(spec));
  }

  mountMockMachine(undefined, {
    machineKey: AUDIT_MACHINE,
    machineName: "studio",
    shell: "hub",
    wrapTransport: (base) => ({
      ...base,
      tunneled: true,
      async fetch(request, options) {
        const url = new URL(request.url, "http://machine.invalid");
        if (url.pathname === "/api/fs/download") {
          const filePath = url.searchParams.get("path") ?? "";
          if (filePath === PENDING_PATH) {
            return new Promise<Response>(() => {});
          }
          if (filePath === MISSING_PATH) {
            return new Response(JSON.stringify({ error: "file not found" }), {
              status: 404,
              headers: { "content-type": "application/json" },
            });
          }
          const blob = blobs.get(filePath);
          if (blob) {
            return new Response(blob, {
              status: 200,
              headers: { "content-type": "image/png" },
            });
          }
        }
        return base.fetch(request, options);
      },
    }),
  });

  renderAuditApp(<MessageImagesFixture />, { machine: AUDIT_MACHINE, icons: true });
}
