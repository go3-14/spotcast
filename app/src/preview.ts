// The rules of the preview pane and the photo grid beside it. Pure functions, so the rules
// are tested without a page. The pane itself is in `components/PreviewPane.tsx`.

import { cleanBlock } from "./format";
import { GRID_COLUMNS, type Item, type View } from "./results";

/** How long the selection must stay put before a preview is asked for. */
export const PREVIEW_DELAY_MS = 120;
/** A preview's longest side in CSS pixels, before the device pixel ratio. */
export const PREVIEW_CSS_PX = 600;
export const PREVIEW_MIN_PX = 64;
export const PREVIEW_MAX_PX = 1600;
/** Tiles in a row of the photo grid while the pane is open. */
export const GRID_WITH_PANE = 3;

/** What the engine sends for a `preview` request. Mirrors `spotcast-proto`. */
export type WireContent =
  | { type: "text"; text: string; first_line: number; truncated: boolean }
  | { type: "image"; jpeg: string; width: number; height: number }
  | { type: "none"; reason: string };

export interface WirePreview {
  file_id: number;
  path: string;
  name: string;
  kind: string;
  size: number;
  modified: number;
  exists: boolean;
  content: WireContent;
}

/** Whether a row can have a preview: files and photos, not apps. */
export function previewable(item: Item | null): item is Exclude<Item, { kind: "app" }> {
  return item !== null && item.kind !== "app";
}

/** The pane is open by default for a file or photo in the Files and Photos views. */
export function paneOpenByDefault(item: Item | null, view: View): boolean {
  return previewable(item) && (view === "files" || view === "photos");
}

/** The number of tiles in a row of the photo grid, for what is on screen. */
export function gridColumns(paneOpen: boolean): number {
  return paneOpen ? GRID_WITH_PANE : GRID_COLUMNS;
}

/** The longest side to ask for: 600 CSS pixels at this density, within the engine's limits. */
export function previewMaxPx(devicePixelRatio: number): number {
  const wanted = Math.round(PREVIEW_CSS_PX * (devicePixelRatio > 0 ? devicePixelRatio : 1));
  return Math.min(PREVIEW_MAX_PX, Math.max(PREVIEW_MIN_PX, wanted));
}

const BYTE_UNITS: [number, "gigabyte" | "megabyte" | "kilobyte"][] = [
  [1e9, "gigabyte"],
  [1e6, "megabyte"],
  [1e3, "kilobyte"],
];

/** A size in plain words: "512 bytes", "2.4 MB". */
export function formatBytes(bytes: number, locale = "en-GB"): string {
  for (const [size, unit] of BYTE_UNITS) {
    if (bytes >= size) {
      return new Intl.NumberFormat(locale, {
        style: "unit",
        unit,
        unitDisplay: "short",
        maximumFractionDigits: 1,
      }).format(bytes / size);
    }
  }
  return new Intl.NumberFormat(locale, {
    style: "unit",
    unit: "byte",
    unitDisplay: "long",
    maximumFractionDigits: 0,
  }).format(bytes);
}

/** A date in plain words, "19 Dec 2026". Nothing when the index has no date (zero). */
export function formatDate(unixSeconds: number, locale = "en-GB"): string {
  if (!Number.isFinite(unixSeconds) || unixSeconds <= 0) return "";
  return new Intl.DateTimeFormat(locale, { day: "numeric", month: "short", year: "numeric" }).format(
    new Date(unixSeconds * 1000),
  );
}

/** Width and height in pixels: "1200 × 800 px". */
export function formatDimensions(width: number, height: number): string {
  return `${width} \u00d7 ${height} px`;
}

/** File kinds whose text is in pages or slides, which have no line numbers. */
const PAGED_KINDS = ["pdf", "document", "presentation"];

/** Whether the text of a preview of this file kind is numbered by line. */
export function hasLineNumbers(kind: string): boolean {
  return !PAGED_KINDS.includes(kind);
}

export interface TextLine {
  number: number;
  text: string;
}

/**
 * The lines of a text preview, numbered from `firstLine`. The text is cleaned but keeps its
 * tabs. A final line break does not start an empty line.
 */
export function textLines(text: string, firstLine: number): TextLine[] {
  const parts = cleanBlock(text).split("\n");
  if (parts.length > 1 && parts[parts.length - 1] === "") parts.pop();
  return parts.map((line, i) => ({ number: firstLine + i, text: line }));
}
