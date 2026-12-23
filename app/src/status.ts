import type { Settings, StatusInfo } from "./engine";

// What the footer says about the engine's work, and when to ask again. Pure functions, so the
// rules are tested without a window.

/** While something is going on and the window is visible. */
export const BUSY_MS = 2000;
/** While the window is visible and nothing is going on. */
export const IDLE_MS = 10000;

/** 1240 becomes "1,240". Done by hand so that it does not depend on the locale. */
export function formatCount(n: number): string {
  return Math.round(n)
    .toString()
    .replace(/\B(?=(\d{3})+(?!\d))/g, ",");
}

/**
 * Seconds as words, rounded to the nearest minute, then to the nearest hour. Under a minute
 * it is not counted at all.
 */
export function formatSeconds(seconds: number): string {
  if (seconds < 60) return "less than a minute";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `about ${minutes} ${minutes === 1 ? "minute" : "minutes"}`;
  const hours = Math.round(seconds / 3600);
  return `about ${hours} ${hours === 1 ? "hour" : "hours"}`;
}

/** The smallest index limit, in megabytes. The engine refuses less. */
export const MIN_INDEX_MB = 100;

/**
 * What the settings page says about the index size: the size in use, against the limit when
 * there is one. Empty for an engine that sends no index. Megabytes are 1,048,576 bytes.
 */
export function indexSizeText(index: StatusInfo["index"]): string {
  if (!index) return "";
  const used = formatCount(Math.floor(index.bytes / 1048576));
  if (index.limit === undefined) return `Index size: ${used} MB, no limit`;
  return `Index size: ${used} MB of ${formatCount(Math.floor(index.limit / 1048576))} MB`;
}

/**
 * A limit typed in the settings, in whole megabytes, or null when it is not one the engine
 * would take (not a whole number, or under the smallest limit).
 */
export function parseIndexLimit(text: string): number | null {
  const trimmed = text.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const mb = Number(trimmed);
  return mb >= MIN_INDEX_MB ? mb : null;
}

/** Work that is left and could run: text and photo jobs that are queued or running. */
export function leftCount(status: StatusInfo): number {
  return status.progress.text.left + status.progress.photos.left;
}

/**
 * Seconds until all the work is done, or undefined when not known. The photo estimate already
 * includes the text time left, so it is used while photos are left.
 */
export function secondsLeft(status: StatusInfo): number | undefined {
  if (leftCount(status) === 0) return undefined;
  const { text, photos } = status.progress;
  return photos.left > 0 ? photos.seconds_left : text.seconds_left;
}

/** True when the poll should be quick: something runs and the engine is not paused. */
export function isBusy(status: StatusInfo | null): boolean {
  if (!status || status.paused) return false;
  return status.scanning || leftCount(status) > 0;
}

/**
 * How long to wait before the next poll, or null when there must be none (the window is
 * hidden). A show polls at once, outside this rule.
 */
export function pollDelay(visible: boolean, status: StatusInfo | null): number | null {
  if (!visible) return null;
  return isBusy(status) ? BUSY_MS : IDLE_MS;
}

/**
 * The footer's status line. `settings` tells whether photos are switched on and whether the
 * battery setting is the one holding the work; without it the photo line is judged by the
 * photos waiting. The order of the checks is the order of what matters to the user.
 */
export function statusText(status: StatusInfo, settings?: Settings | null): string {
  const left = leftCount(status);
  if (status.scanning) return "Looking through folders…";
  if (status.paused) return "Paused";
  // Held work is not counted as left, so no time is given while the index is full.
  if (status.index?.full) return "Index full: new files are found by name only";
  if (status.on_battery && settings?.battery === "pause" && left > 0) return "Paused on battery";
  if (left > 0) {
    const seconds = secondsLeft(status);
    const files = `${formatCount(left)} ${left === 1 ? "file" : "files"} left`;
    if (seconds === undefined) return `Indexing: ${files}`;
    return `Indexing: ${files}, ${formatSeconds(seconds)}`;
  }
  const photosOn = settings ? settings.photos : status.photos.waiting > 0;
  if (photosOn && status.photos.model === "missing") return "Photos need their model";
  if (status.failed > 0) {
    const n = status.failed;
    return `${formatCount(n)} ${n === 1 ? "file" : "files"} could not be read`;
  }
  return "";
}
