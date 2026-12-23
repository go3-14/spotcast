// The list of results and the two rules it exists for:
//   1. The selected result never changes because new results arrive.
//   2. Results of an older query are never shown as if they were the newest one's.
// Everything here is a pure function of the state and an action, so both rules are tested
// without a page.

import { type Part, cleanParts } from "./format";

export type Kind = "app" | "file" | "photo";
export type View = "all" | "apps" | "files" | "photos";
export const VIEWS: readonly View[] = ["all", "apps", "files", "photos"];

/** The most rows of a section the All view shows. */
export const ALL_LIMITS = { apps: 4, files: 6 } as const;
/** Tiles in one row of the photo grid. */
export const GRID_COLUMNS = 5;

interface WirePart {
  text: string;
  hit?: boolean;
}

export interface WireApp {
  id: string;
  name: string;
  comment?: string | null;
  icon?: string | null;
  name_parts?: WirePart[];
}

export interface WireFile {
  id: number;
  path: string;
  name: string;
  kind: string;
  modified?: number;
  name_parts?: WirePart[];
  snippet_parts?: WirePart[];
  line?: number | null;
  page?: number | null;
  heading?: string | null;
  reason: string;
  score?: number | null;
  /** The other ways a picture was found, when it also looks like the query. */
  also?: string[];
}

/** What the program sends for each reply of the newest search. */
export interface WireReply {
  generation: number;
  complete: boolean;
  apps?: WireApp[];
  items?: WireFile[];
  photos?: WireFile[];
}

export interface AppItem {
  key: string;
  kind: "app";
  id: string;
  name: string;
  comment: string;
  nameParts: Part[];
  sig: string;
}

export interface FileItem {
  key: string;
  kind: "file" | "photo";
  id: number;
  path: string;
  name: string;
  fileKind: string;
  nameParts: Part[];
  snippetParts: Part[];
  line: number | null;
  page: number | null;
  heading: string | null;
  reason: string;
  /** The other ways a picture was found, when it also looks like the query. */
  also: string[];
  /** How well a picture looks like the query (higher is better); null for a file. */
  score: number | null;
  sig: string;
}

/** A result, as handed to `onSelect` and `onActivate`. */
export type Item = AppItem | FileItem;

export interface Sections {
  apps: Item[];
  files: Item[];
  photos: Item[];
}

export type Motion =
  | "up"
  | "down"
  | "left"
  | "right"
  | "pageUp"
  | "pageDown"
  | "home"
  | "end";

export interface State {
  query: string;
  /** The newest query's number. Replies of any other are ignored. */
  generation: number;
  view: View;
  /** The rows on screen. While `pending` they belong to an older query. */
  sections: Sections;
  selectedKey: string | null;
  /**
   * The user has moved or clicked the selection since the newest query. Until then the first
   * row is selected, also after the last reply moves rows; after that the selection stays on
   * the user's item.
   */
  touched: boolean;
  /** The newest query's last reply has come. */
  complete: boolean;
  /** No reply of the newest query has come yet. */
  pending: boolean;
  /** Enter was pressed while `pending`: activate the first reply's selection. */
  enterPending: boolean;
  /** An item to activate now. The page activates it and sends `activated`. */
  toActivate: Item | null;
  /** The photo model has been silent for a while. */
  photosSlow: boolean;
}

export type Action =
  | { type: "query"; query: string; generation: number }
  | { type: "reply"; reply: WireReply }
  | { type: "expire"; generation: number }
  | { type: "slow"; generation: number }
  | { type: "view"; view: View }
  | { type: "select"; key: string }
  | { type: "move"; motion: Motion; page: number; columns: number }
  | { type: "enter" }
  | { type: "activated" }
  | { type: "hide" };

export const initialState: State = {
  query: "",
  generation: 0,
  view: "all",
  sections: { apps: [], files: [], photos: [] },
  selectedKey: null,
  touched: false,
  complete: false,
  pending: true,
  enterPending: false,
  toActivate: null,
  photosSlow: false,
};

export function appItem(app: WireApp): AppItem {
  return {
    key: `app:${app.id}`,
    kind: "app",
    id: app.id,
    name: cleanParts([{ text: app.name }]).map((p) => p.text).join(""),
    comment: cleanParts([{ text: app.comment ?? "" }], true).map((p) => p.text).join(""),
    nameParts: cleanParts(app.name_parts?.length ? app.name_parts : [{ text: app.name }]),
    sig: JSON.stringify(app),
  };
}

/**
 * The row of a file. A picture has the same key in the Files list and in the Photos grid, so
 * the selection stays on it when it moves between the two, and when a later reply moves it.
 */
export function fileItem(file: WireFile, kind: "file" | "photo"): FileItem {
  const picture = kind === "photo" || file.kind === "image";
  return {
    key: `${picture ? "photo" : "file"}:${file.id}`,
    kind,
    id: file.id,
    path: file.path,
    name: cleanParts([{ text: file.name }]).map((p) => p.text).join(""),
    fileKind: file.kind,
    nameParts: cleanParts(file.name_parts?.length ? file.name_parts : [{ text: file.name }]),
    snippetParts: cleanParts(file.snippet_parts ?? [], true),
    line: file.line ?? null,
    page: file.page ?? null,
    heading: file.heading?.trim() || null,
    reason: file.reason,
    also: file.also ?? [],
    score: file.score ?? null,
    sig: JSON.stringify(file),
  };
}

/** A picture that the Photos grid shows because it looks like the query. */
function looksLike(file: WireFile): boolean {
  return file.reason === "looks_like" || (file.also ?? []).includes("looks_like");
}

/** The longest heading shown, in characters. A longer one ends with an ellipsis. */
export const HEADING_LIMIT = 60;

/**
 * Where a hit is in a document: "slide 3 · Results" for a presentation, "page 2" for other
 * documents, and the heading alone when there is no page. Empty when the place is not known.
 */
export function placeLabel(fileKind: string, page: number | null, heading: string | null): string {
  const parts: string[] = [];
  if (page !== null) parts.push(`${fileKind === "presentation" ? "slide" : "page"} ${page}`);
  if (heading) {
    const oneLine = Array.from(heading.split(/\s+/).filter(Boolean).join(" "));
    parts.push(
      oneLine.length <= HEADING_LIMIT ? oneLine.join("") : `${oneLine.slice(0, HEADING_LIMIT - 1).join("")}…`,
    );
  }
  return parts.join(" · ");
}

function unique(items: Item[]): Item[] {
  const seen = new Set<string>();
  return items.filter((item) => !seen.has(item.key) && !!seen.add(item.key));
}

/**
 * The Photos grid in visual order: highest score first over the results that look like the query
 * and the photos together. Items without a score go last, in the order they came.
 */
export function byScore(items: Item[]): Item[] {
  const score = (item: Item) => (item.kind === "app" || item.score === null ? -Infinity : item.score);
  return items
    .map((item, index) => ({ item, index }))
    .sort((a, b) => score(b.item) - score(a.item) || a.index - b.index)
    .map(({ item }) => item);
}

/**
 * The rows of a reply. The Files list has every result. The Photos grid has the results that
 * look like the query and the photos that were not in the results, in visual order (see byScore).
 */
function fresh(reply: WireReply): Sections {
  const items = reply.items ?? [];
  return {
    apps: unique((reply.apps ?? []).map(appItem)),
    files: unique(items.map((f) => fileItem(f, "file"))),
    photos: byScore(
      unique([
        ...items.filter(looksLike).map((f) => fileItem(f, "photo")),
        ...(reply.photos ?? []).map((f) => fileItem(f, "photo")),
      ]),
    ),
  };
}

/** The photos that are not among the given files. */
function photosNotIn(photos: Item[], files: Item[]): Item[] {
  const inFiles = new Set(files.map((item) => item.key));
  return photos.filter((item) => !inFiles.has(item.key));
}

/**
 * Merges a later reply of the same query into the rows on screen. Rows keep their place and
 * their order; a row the reply no longer has stays only if it is selected; changed content
 * is replaced in place; new rows go to the end.
 *
 * `reorder` is for the last reply when a picture was found both ways: that picture can move up
 * then, so the rows take the reply's order. The selected row stays selected wherever it goes,
 * and a row the reply no longer has stays at the end only if it is selected.
 */
export function mergeSection(
  shown: Item[],
  incoming: Item[],
  selectedKey: string | null,
  reorder = false,
): Item[] {
  if (reorder) return reorderSection(shown, incoming, selectedKey);
  const byKey = new Map(incoming.map((item) => [item.key, item]));
  const out: Item[] = [];
  const seen = new Set<string>();
  for (const old of shown) {
    const next = byKey.get(old.key);
    if (next) {
      out.push(next.sig === old.sig ? old : next);
      seen.add(old.key);
    } else if (old.key === selectedKey) {
      out.push(old);
      seen.add(old.key);
    }
  }
  for (const item of incoming) if (!seen.has(item.key)) out.push(item);
  return out;
}

function reorderSection(shown: Item[], incoming: Item[], selectedKey: string | null): Item[] {
  const before = new Map(shown.map((item) => [item.key, item]));
  const keys = new Set(incoming.map((item) => item.key));
  const out = incoming.map((item) => {
    const old = before.get(item.key);
    return old && old.sig === item.sig ? old : item;
  });
  const selected = shown.find((item) => item.key === selectedKey);
  if (selected && !keys.has(selected.key)) out.push(selected);
  return out;
}

/** The rows the view shows, in order, section by section. */
export function visibleSections(sections: Sections, view: View): Sections {
  switch (view) {
    case "all": {
      // Only the files All shows take their pictures out of the grid. A picture below the cut
      // of the files is still a photo here.
      const files = sections.files.slice(0, ALL_LIMITS.files);
      return {
        apps: sections.apps.slice(0, ALL_LIMITS.apps),
        files,
        photos: photosNotIn(sections.photos, files),
      };
    }
    case "apps":
      return { apps: sections.apps, files: [], photos: [] };
    case "files":
      return { apps: [], files: sections.files, photos: [] };
    case "photos":
      return { apps: [], files: [], photos: sections.photos };
  }
}

export function visibleItems(state: Pick<State, "sections" | "view">): Item[] {
  const v = visibleSections(state.sections, state.view);
  return [...v.apps, ...v.files, ...v.photos];
}

/** The number on each tab: what the tab shows. The All count has each picture once. */
export function counts(sections: Sections): Record<View, number> {
  const apps = sections.apps.length;
  const files = sections.files.length;
  const photos = sections.photos.length;
  // A picture among the files is counted there, and not again as a photo.
  const under = photosNotIn(sections.photos, sections.files).length;
  return { all: apps + files + under, apps, files, photos };
}

export function selectedItem(state: State): Item | null {
  if (state.selectedKey === null) return null;
  return visibleItems(state).find((item) => item.key === state.selectedKey) ?? null;
}

function firstKey(state: Pick<State, "sections" | "view">): string | null {
  return visibleItems(state)[0]?.key ?? null;
}

/**
 * The index to select after `motion`, in the visible rows (photos last, in a grid).
 * `columns` is the number of tiles in a row of the grid on screen, which depends on whether
 * the preview pane is open; keys must move the way the layout is drawn.
 */
export function moveIndex(
  items: readonly Item[],
  current: number,
  motion: Motion,
  page: number,
  columns: number,
): number {
  if (items.length === 0) return -1;
  const last = items.length - 1;
  if (current < 0) return motion === "end" ? last : 0;
  const listCount = items.findIndex((item) => item.kind === "photo");
  const lists = listCount < 0 ? items.length : listCount;
  const inGrid = current >= lists;
  const p = current - lists;
  const photos = items.length - lists;
  const clamp = (n: number) => Math.max(0, Math.min(last, n));
  switch (motion) {
    case "home":
      return 0;
    case "end":
      return last;
    case "left":
      return inGrid ? clamp(Math.max(current - 1, lists)) : current;
    case "right":
      return inGrid ? clamp(current + 1) : current;
    case "down":
      if (!inGrid) return clamp(current + 1);
      if (p + columns < photos) return current + columns;
      // Below a shorter last row: its end.
      return Math.floor(p / columns) < Math.floor((photos - 1) / columns) ? last : current;
    case "up":
      if (!inGrid) return clamp(current - 1);
      if (p >= columns) return current - columns;
      return lists > 0 ? lists - 1 : current;
    case "pageDown":
      return clamp(current + (inGrid ? 2 * columns : page));
    case "pageUp":
      return clamp(current - (inGrid ? 2 * columns : page));
  }
}

export function reduce(state: State, action: Action): State {
  switch (action.type) {
    case "query": {
      if (action.generation <= state.generation) return state;
      return {
        ...state,
        query: action.query,
        generation: action.generation,
        touched: false,
        complete: false,
        pending: true,
        enterPending: false,
        toActivate: null,
        photosSlow: false,
      };
    }
    case "reply": {
      const reply = action.reply;
      if (reply.generation !== state.generation) return state;
      const incoming = fresh(reply);
      if (state.pending) {
        const next: State = {
          ...state,
          sections: incoming,
          complete: reply.complete,
          pending: false,
          enterPending: false,
        };
        next.selectedKey = firstKey(next);
        if (state.enterPending && next.selectedKey !== null) {
          next.toActivate = selectedItem(next);
        }
        return next;
      }
      // The last reply can move a picture that the text and the look both found: then the rows
      // take its order. Any other reply keeps the rows where they are.
      // The grid is in visual order, which the last reply can change, so it takes the last reply's order.
      const last = reply.complete && (reply.items ?? []).some((f) => (f.also ?? []).length > 0);
      const sections: Sections = {
        apps: mergeSection(state.sections.apps, incoming.apps, state.selectedKey, last),
        files: mergeSection(state.sections.files, incoming.files, state.selectedKey, last),
        photos: mergeSection(state.sections.photos, incoming.photos, state.selectedKey, reply.complete),
      };
      const next: State = { ...state, sections, complete: reply.complete };
      // Until the user moves or clicks, the first row is selected: the rows may have moved. After
      // that the selection stays on its item, and only falls back to the first row if it is gone.
      const kept = visibleItems(next).some((item) => item.key === next.selectedKey);
      if (!state.touched || !kept) next.selectedKey = firstKey(next);
      return next;
    }
    case "expire": {
      if (action.generation !== state.generation || !state.pending) return state;
      return { ...state, sections: { apps: [], files: [], photos: [] }, selectedKey: null };
    }
    case "slow": {
      if (action.generation !== state.generation || state.complete || state.photosSlow) return state;
      return { ...state, photosSlow: true };
    }
    case "view": {
      if (action.view === state.view) return state;
      const next: State = { ...state, view: action.view };
      if (!visibleItems(next).some((item) => item.key === next.selectedKey)) {
        next.selectedKey = firstKey(next);
      }
      return next;
    }
    case "select": {
      if (state.pending) return state;
      if (!visibleItems(state).some((item) => item.key === action.key)) return state;
      return { ...state, touched: true, selectedKey: action.key };
    }
    case "move": {
      if (state.pending) return state;
      const items = visibleItems(state);
      const current = items.findIndex((item) => item.key === state.selectedKey);
      const index = moveIndex(items, current, action.motion, action.page, action.columns);
      const key = items[index]?.key ?? state.selectedKey;
      return { ...state, touched: true, selectedKey: key };
    }
    case "enter": {
      if (state.pending) return { ...state, enterPending: true };
      const item = selectedItem(state);
      return item ? { ...state, toActivate: item } : state;
    }
    case "activated":
      return state.toActivate ? { ...state, toActivate: null } : state;
    case "hide":
      return state.enterPending ? { ...state, enterPending: false } : state;
  }
}
