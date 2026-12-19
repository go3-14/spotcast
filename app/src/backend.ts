import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Every call to Tauri is here, so that the components can be tested without it.

export interface Backend {
  /** Calls `callback` each time the window has just been shown. Returns a way to stop. */
  onShown(callback: () => void): Promise<() => void>;
  /** Asks the program to hide the window. */
  hide(): Promise<void>;
  /** Tells the program that the page can be shown. It is called once, after `onShown`. */
  pageReady(): Promise<void>;
  /** Tells the program that a frame was painted after the window was shown. */
  painted(): Promise<void>;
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
  };
}
