import { vi } from "vitest";
import type { Backend, EngineState } from "../backend";
import type { CommonFolder, Failure, Folder, Settings, StatusInfo } from "../engine";
import type { WireReply } from "../results";

// A fake backend with a fake engine behind `request`. The engine keeps settings and folders,
// refuses what the real one refuses (an overlap with home, a bad battery value), and can hold a
// reply back so a test can start two changes before the first answers.

type Body = { type: string; [field: string]: unknown };

export const HOME = "/home/u";
export const NOT_RUNNING = "The search engine is not running. Start it with `spotcastd`.";

/** The settings a fresh engine has, as the fake gives them. */
export function makeSettings(patch: Partial<Settings> = {}): Settings {
  return { contents: true, photos: true, battery: "slow", excluded: [], ...patch } as Settings;
}

export function makeStatus(patch: Partial<StatusInfo> = {}): StatusInfo {
  return {
    version: "0.1.0",
    files: 0,
    folders: 1,
    waiting: 0,
    retrying: 0,
    running: 0,
    failed: 0,
    paused: false,
    on_battery: false,
    scanning: false,
    watched: 0,
    unwatched: 0,
    photos: { indexed: 0, waiting: 0, model: "ready" },
    image_text: { waiting: 0, folders: 0, model: "ready" },
    problems: [],
    progress: {
      text: { done: 0, left: 0 },
      photos: { done: 0, left: 0 },
    },
    ...patch,
  };
}

export function fakeEngine(options: { folders?: Folder[]; settings?: Partial<Settings>; status?: Partial<StatusInfo> } = {}) {
  let results: ((reply: WireReply) => void) | undefined;
  let engine: ((state: EngineState) => void) | undefined;
  let shown: (() => void) | undefined;
  const searches: { query: string; generation: number }[] = [];
  const calls: Body[] = [];
  const hold = new Map<string, Promise<void>[]>();
  const failNext = new Map<string, string>();
  let down = false;
  const common: CommonFolder[] = [
    { name: "Documents", path: `${HOME}/Documents` },
    { name: "Pictures", path: `${HOME}/Pictures` },
    { name: "Downloads", path: `${HOME}/Downloads` },
    { name: "Desktop", path: `${HOME}/Desktop` },
    { name: "Home", path: HOME },
  ];

  const state = {
    status: makeStatus({ folders: (options.folders ?? []).length, ...options.status }),
    settings: makeSettings(options.settings),
    folders: [...(options.folders ?? [])] as Folder[],
    failures: [] as Failure[],
    nextId: 100,
  };

  const refusal = (body: Body): string | null => {
    if (body.type === "add_folder") {
      const path = body.path as string;
      if (path === HOME && state.folders.some((f) => f.path !== HOME)) {
        return "That folder holds other folders you chose. Remove them first.";
      }
      if (state.folders.some((f) => f.path === HOME)) {
        return "That folder is inside a folder you chose already.";
      }
    }
    if (body.type === "change_settings" && body.battery !== undefined && !["slow", "pause", "normal"].includes(body.battery as string)) {
      return "The battery setting must be slow, pause or normal.";
    }
    if (body.type === "change_settings" && typeof body.max_index_mb === "number" && body.max_index_mb < 100) {
      return "The index limit must be at least 100 MB, or off to have no limit.";
    }
    return null;
  };

  async function handle(body: Body): Promise<Record<string, unknown>> {
    const gate = hold.get(body.type)?.shift();
    if (gate) await gate;
    const failure = failNext.get(body.type);
    if (failure !== undefined) {
      failNext.delete(body.type);
      return { type: "error", code: "invalid", message: failure };
    }
    const refused = refusal(body);
    if (refused) return { type: "error", code: "invalid", message: refused };
    switch (body.type) {
      case "status":
        return { type: "status", ...state.status };
      case "settings":
        return { type: "settings", settings: state.settings };
      case "change_settings": {
        const next = { ...state.settings };
        for (const key of ["contents", "photos", "battery", "excluded", "max_index_mb"] as const) {
          if (body[key] !== undefined) (next as Record<string, unknown>)[key] = body[key];
        }
        state.settings = next;
        return { type: "settings", settings: next };
      }
      case "folders":
        return { type: "folders", folders: state.folders };
      case "add_folder": {
        const folder: Folder = { id: state.nextId++, path: body.path as string, state: "ready", added_at: 0, read_images: false };
        state.folders.push(folder);
        state.status = { ...state.status, folders: state.folders.length };
        return { type: "folder", folder };
      }
      case "set_folder": {
        const folder = state.folders.find((f) => f.path === body.path);
        if (!folder) return { type: "error", code: "not_found", message: "That folder has not been added." };
        folder.read_images = body.read_images as boolean;
        state.status = {
          ...state.status,
          image_text: { ...state.status.image_text!, folders: state.folders.filter((f) => f.read_images).length },
        };
        return { type: "folder", folder };
      }
      case "remove_folder":
        state.folders = state.folders.filter((f) => f.path !== body.path);
        state.status = { ...state.status, folders: state.folders.length };
        return { type: "done" };
      case "pause":
        state.status = { ...state.status, paused: true };
        return { type: "done" };
      case "resume":
        state.status = { ...state.status, paused: false };
        return { type: "done" };
      case "retry_failed":
        return { type: "done" };
      case "failures":
        return { type: "failures", failures: state.failures };
      default:
        return { type: "error", code: "bad_request", message: "unknown request" };
    }
  }

  const backend: Backend = {
    onShown: vi.fn(async (callback) => {
      shown = callback;
      return () => {};
    }),
    hide: vi.fn(async () => {}),
    act: vi.fn(async () => {}),
    preview: vi.fn(() => new Promise<never>(() => {})),
    pageReady: vi.fn(async () => {}),
    painted: vi.fn(async () => {}),
    search: vi.fn(async (query: string, generation: number) => {
      searches.push({ query, generation });
    }),
    onResults: vi.fn(async (callback) => {
      results = callback;
      return () => {};
    }),
    onEngineState: vi.fn(async (callback) => {
      engine = callback;
      return () => {};
    }),
    engineState: vi.fn(async () => ({ connected: true })),
    home: vi.fn(async () => HOME),
    request: vi.fn(async (body: Body) => {
      calls.push(body);
      if (down) throw NOT_RUNNING;
      return handle(body);
    }),
    resultsPainted: vi.fn(async () => {}),
    commonFolders: vi.fn(async () => common),
  };

  return {
    backend,
    calls,
    searches,
    /** The window was shown. */
    show: () => shown?.(),
    reply: (reply: WireReply) => results?.(reply),
    setEngine: (state: EngineState) => engine?.(state),
    /** The engine's status as it is now, for the next poll. */
    setStatus: (patch: Partial<StatusInfo>) => {
      state.status = { ...state.status, ...patch };
    },
    /** Makes every request fail as if the engine were not running. */
    setDown: (value: boolean) => {
      down = value;
    },
    /** The next request of this type waits until `release()` is called. */
    holdNext(type: string): () => void {
      let release!: () => void;
      const gate = new Promise<void>((resolve) => (release = resolve));
      const list = hold.get(type) ?? [];
      list.push(gate);
      hold.set(type, list);
      return release;
    },
    /** The next request of this type is refused with this sentence. */
    refuseNext: (type: string, message: string) => failNext.set(type, message),
    state,
  };
}
