import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { WireReply } from "./results";
import type { ActionCommand } from "./actions";

// Every call to Tauri is here, so that the components can be tested without it.

export interface EngineState {
  connected: boolean;
  message?: string;
}

export interface Backend {
  /** Calls `callback` each time the window has just been shown. Returns a way to stop. */
  onShown(callback: () => void): Promise<() => void>;
  /** Asks the program to hide the window. */
  hide(): Promise<void>;
  /** Tells the program that the page can be shown. It is called once, after `onShown`. */
  pageReady(): Promise<void>;
  /** Tells the program that a frame was painted after the window was shown. */
  painted(): Promise<void>;
  /** Starts a search. Every key press has its own, higher `generation`. */
  search(query: string, generation: number): Promise<void>;
  /** Replies of the newest search. */
  onResults(callback: (reply: WireReply) => void): Promise<() => void>;
  onEngineState(callback: (state: EngineState) => void): Promise<() => void>;
  engineState(): Promise<EngineState>;
  /** The home folder, for writing `~`. */
  home(): Promise<string | null>;
  /** One request on a connection of its own, for later commands. Rejects with a sentence. */
  request(body: { type: string; [field: string]: unknown }): Promise<unknown>;
  /** How long the first results of a search took from the key press to the paint. */
  resultsPainted(generation: number, millis: number): Promise<void>;
  /**
   * Runs an action on a result. Resolves when it has been accepted (an open or reveal may
   * take a moment after that); the program hides the launcher then. Rejects with a sentence
   * for the user, and the launcher is shown again.
   */
  act(command: ActionCommand, args: Record<string, unknown>): Promise<void>;
}

export function tauriBackend(): Backend {
  return {
    async onShown(callback) {
      return listen("launcher-shown", callback);
    },
    async hide() {
      await invoke("hide_launcher");
    },
    async pageReady() {
      await invoke("page_ready");
    },
    async painted() {
      await invoke("painted");
    },
    async search(query, generation) {
      await invoke("search", { query, generation });
    },
    async onResults(callback) {
      return listen<WireReply>("results", (event) => callback(event.payload));
    },
    async onEngineState(callback) {
      return listen<EngineState>("engine-state", (event) => callback(event.payload));
    },
    async engineState() {
      return invoke<EngineState>("engine_state");
    },
    async home() {
      const info = await invoke<{ home: string | null }>("launcher_info");
      return info.home;
    },
    async request(body) {
      return invoke("engine_request", { body });
    },
    async resultsPainted(generation, millis) {
      await invoke("results_painted", { generation, millis });
    },
    async act(command, args) {
      await invoke(command, args);
    },
  };
}
