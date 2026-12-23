import { EngineApi, EngineError, type Settings } from "./engine";

// The settings as the page shows them. A change shows at once (optimistic) and is sent through
// the engine's one queue, so changes go one at a time and each sends the newest values. When the
// engine refuses a change, that setting goes back to what the engine last said.

export type Field = keyof Settings;

export interface SettingsView {
  /** What the page shows: the engine's settings with the changes not yet confirmed. */
  settings: Settings | null;
  /** True while a change is queued or being sent. */
  saving: boolean;
  /** The engine's words for the last refused change, per setting. */
  errors: Partial<Record<Field | "load", string>>;
}

/** An engine without a limit sends none. The page keeps null for it, so a change can send it. */
function withLimit(settings: Settings): Settings {
  return { ...settings, max_index_mb: settings.max_index_mb ?? null };
}

function messageOf(error: unknown): string {
  if (error instanceof EngineError) return error.message;
  return "The search engine did not answer.";
}

export class SettingsStore {
  private committed: Settings | null = null;
  private intended: Settings | null = null;
  /** Fields changed but not yet sent. */
  private dirty = new Set<Field>();
  private queued = 0;
  private errors: SettingsView["errors"] = {};
  private view: SettingsView = { settings: null, saving: false, errors: {} };
  private listeners = new Set<() => void>();

  /** Called after each change the engine confirmed, so that the status can be asked again. */
  constructor(
    private readonly api: EngineApi,
    private readonly onSaved?: () => void,
  ) {}

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getSnapshot = (): SettingsView => this.view;

  private publish() {
    this.view = {
      settings: this.intended,
      saving: this.queued > 0,
      errors: { ...this.errors },
    };
    for (const listener of this.listeners) listener();
  }

  /** Reads the engine's settings. Changes not yet sent are kept on top of them. */
  async load(): Promise<void> {
    try {
      const fresh = withLimit(await this.api.settings());
      this.committed = fresh;
      this.intended = { ...fresh, ...this.pick(this.intended, this.dirty) };
      delete this.errors.load;
    } catch (error) {
      this.errors.load = messageOf(error);
    }
    this.publish();
  }

  change<K extends "contents" | "photos" | "battery">(field: K, value: Settings[K]): void {
    if (!this.intended) return;
    this.intended = { ...this.intended, [field]: value };
    this.schedule([field]);
  }

  /** Sets the index size limit in megabytes, or removes it with null. */
  changeIndexLimit(megabytes: number | null): void {
    if (!this.intended) return;
    this.intended = { ...this.intended, max_index_mb: megabytes };
    this.schedule(["max_index_mb"]);
  }

  /** Edits the excluded list. The edit is made on the newest list, not on the one last sent. */
  editExcluded(edit: (list: string[]) => string[]): void {
    if (!this.intended) return;
    this.intended = { ...this.intended, excluded: edit(this.intended.excluded) };
    this.schedule(["excluded"]);
  }

  private schedule(fields: Field[]) {
    for (const field of fields) {
      this.dirty.add(field);
      delete this.errors[field];
    }
    this.queued += 1;
    this.publish();
    void this.api
      .mutate(() => this.send())
      .finally(() => {
        this.queued -= 1;
        this.publish();
      });
  }

  /** Sends every field changed so far, with its newest value. Runs after the ones before. */
  private async send(): Promise<void> {
    if (this.dirty.size === 0 || !this.intended) return;
    const fields = [...this.dirty];
    this.dirty.clear();
    const body = this.pick(this.intended, new Set(fields)) as Partial<Settings>;
    try {
      const next = withLimit(await this.api.changeSettings(body));
      this.committed = next;
      // Fields changed again while this was on its way stay as the user left them.
      this.intended = { ...next, ...this.pick(this.intended, this.dirty) };
      this.onSaved?.();
    } catch (error) {
      const message = messageOf(error);
      for (const field of fields) {
        this.errors[field] = message;
        // Back to the true state, unless the user has already changed it again.
        if (!this.dirty.has(field) && this.committed && this.intended) {
          this.intended = { ...this.intended, [field]: this.committed[field] } as Settings;
        }
      }
    }
    this.publish();
  }

  private pick(from: Settings | null, keys: Set<Field>): Partial<Settings> {
    const out: Record<string, unknown> = {};
    if (from) for (const key of keys) out[key] = from[key];
    return out as Partial<Settings>;
  }
}
