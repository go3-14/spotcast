import type { Backend } from "./backend";

// Typed calls to the engine, through `engine_request`. Mutations run one at a time, so two
// quick changes can never overtake each other.

export interface KindProgress {
  done: number;
  left: number;
  /** Seconds until done, from the speed measured so far. Absent when not known. */
  seconds_left?: number;
}

export interface StatusInfo {
  version: string;
  files: number;
  /** The number of chosen folders. Zero on a fresh install. */
  folders: number;
  waiting: number;
  retrying: number;
  running: number;
  failed: number;
  paused: boolean;
  on_battery: boolean;
  scanning: boolean;
  watched: number;
  unwatched: number;
  photos: { indexed: number; waiting: number; model: "ready" | "missing" | string };
  /** Text read from pictures. Absent from older engines. */
  image_text?: { waiting: number; folders: number; model: "ready" | "missing" | string };
  problems: string[];
  progress: { text: KindProgress; photos: KindProgress };
  /** The size of the index against its limit, in bytes. Absent from older engines. */
  index?: { bytes: number; limit?: number; full: boolean };
}

export interface Settings {
  contents: boolean;
  photos: boolean;
  /** "slow", "pause" or "normal". */
  battery: string;
  excluded: string[];
  /** The index size limit in megabytes. Absent, or null in a change, means no limit. */
  max_index_mb?: number | null;
}

export interface Folder {
  id: number;
  path: string;
  /** new, ready, unavailable or emptied. */
  state: string;
  added_at: number;
  /** Whether text in the pictures of the folder is read. Absent from older engines: off. */
  read_images?: boolean;
}

export interface Failure {
  file_id: number;
  path: string;
  job: string;
  attempts: number;
  error: string;
}

/** A folder the page may suggest. Only folders that exist are sent. */
export interface CommonFolder {
  name: string;
  path: string;
}

/** An error the engine (or the link to it) reported, in its own words. */
export class EngineError extends Error {}

type Reply = { type: string; [field: string]: unknown };

const FAILURE_LIST = 50;

export class EngineApi {
  private queue: Promise<unknown> = Promise.resolve();

  constructor(private readonly backend: Backend) {}

  /** Runs a change after the ones before it. Never throws into the queue itself. */
  mutate<T>(task: () => Promise<T>): Promise<T> {
    const run = this.queue.then(task);
    this.queue = run.catch(() => undefined);
    return run;
  }

  async send(body: { type: string; [field: string]: unknown }): Promise<Reply> {
    let reply: unknown;
    try {
      reply = await this.backend.request(body);
    } catch (error) {
      throw new EngineError(typeof error === "string" ? error : "The search engine did not answer.");
    }
    const r = reply as Reply;
    if (r.type === "error") throw new EngineError(String(r.message ?? "The search engine refused the change."));
    return r;
  }

  status(): Promise<StatusInfo> {
    return this.send({ type: "status" }) as Promise<StatusInfo & Reply>;
  }

  async settings(): Promise<Settings> {
    return (await this.send({ type: "settings" })).settings as Settings;
  }

  /**
   * Changes only the fields given. Replies with the settings as they are after the change. Not
   * queued itself: the caller runs it inside `mutate`, so it can build the change from the newest
   * values when its turn comes.
   */
  async changeSettings(change: Partial<Settings>): Promise<Settings> {
    return (await this.send({ type: "change_settings", ...change })).settings as Settings;
  }

  async folders(): Promise<Folder[]> {
    return (await this.send({ type: "folders" })).folders as Folder[];
  }

  addFolder(path: string): Promise<Folder> {
    return this.mutate(async () => (await this.send({ type: "add_folder", path })).folder as Folder);
  }

  /** Switches text in the pictures of a folder on or off. Replies with the folder as it is now. */
  setReadImages(path: string, on: boolean): Promise<Folder> {
    return this.mutate(
      async () => (await this.send({ type: "set_folder", path, read_images: on })).folder as Folder,
    );
  }

  removeFolder(path: string): Promise<void> {
    return this.mutate(async () => {
      await this.send({ type: "remove_folder", path });
    });
  }

  pause(): Promise<void> {
    return this.mutate(async () => {
      await this.send({ type: "pause" });
    });
  }

  resume(): Promise<void> {
    return this.mutate(async () => {
      await this.send({ type: "resume" });
    });
  }

  retryFailed(): Promise<void> {
    return this.mutate(async () => {
      await this.send({ type: "retry_failed" });
    });
  }

  async failures(): Promise<Failure[]> {
    return (await this.send({ type: "failures", limit: FAILURE_LIST })).failures as Failure[];
  }

  async commonFolders(): Promise<CommonFolder[]> {
    return (await this.backend.commonFolders?.()) ?? [];
  }

  home(): Promise<string | null> {
    return this.backend.home();
  }
}
