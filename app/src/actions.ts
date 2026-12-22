// What can be done with a result, and which key does it. Pure functions, so the menu, the
// footer and the keys agree and are tested without a page.

import type { Item } from "./results";

export type ActionId = "open" | "reveal" | "copy";

/** The commands the program has for results. The page sends only ids and paths from a search. */
export type ActionCommand = "open_file" | "reveal_file" | "copy_path" | "launch_app";

export interface ActionDef {
  id: ActionId;
  label: string;
  /** The key that does this action, as the footer and the menu show it. */
  shortcut: string;
}

const OPEN: ActionDef = { id: "open", label: "Open", shortcut: "Enter" };
const REVEAL: ActionDef = { id: "reveal", label: "Show in folder", shortcut: "Ctrl+Enter" };
const COPY: ActionDef = { id: "copy", label: "Copy path", shortcut: "Ctrl+Shift+C" };

/** The actions of the menu for an item, in the order the menu lists them. */
export function actionsFor(item: Item): ActionDef[] {
  return item.kind === "app" ? [OPEN] : [OPEN, REVEAL, COPY];
}

/** The footer line for the selected item: its main keys, short enough for one line at 760 px. */
export function footerHints(item: Item | null): string {
  if (item === null) return "Esc close";
  if (item.kind === "app") return "Enter open · Ctrl+K actions · Esc close";
  return "Enter open · Ctrl+Enter show in folder · Ctrl+K actions · Esc close";
}

/**
 * The program command for an action on an item, and its arguments. Null when the item has
 * no such action (copying an app's path, for example). Field names are camelCase: Tauri
 * passes them to the command's snake_case parameters.
 */
export function commandFor(
  item: Item,
  action: ActionId,
): { command: ActionCommand; args: Record<string, unknown> } | null {
  if (item.kind === "app") {
    return action === "open" ? { command: "launch_app", args: { id: item.id } } : null;
  }
  const args = { fileId: item.id, path: item.path };
  switch (action) {
    case "open":
      // A document opens at the page or line of the match. Photos have none, so they open as before.
      return {
        command: "open_file",
        args: item.kind === "file" ? { ...args, page: item.page, line: item.line } : args,
      };
    case "reveal":
      return { command: "reveal_file", args };
    case "copy":
      return { command: "copy_path", args };
  }
}

/** The address of an app's icon. The program answers it; the page gives only the id. */
export function appIconUrl(id: string): string {
  return `appicon://localhost/${encodeURIComponent(id)}`;
}

/** Keys that only change which text is typed or where the caret is: they close the menu. */
export function typesText(event: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "metaKey">): boolean {
  if (event.ctrlKey || event.altKey || event.metaKey) return false;
  if (event.key === "Backspace" || event.key === "Delete") return true;
  if (event.key === "ArrowLeft" || event.key === "ArrowRight") return true;
  return event.key.length === 1;
}

/** Keys that are only modifiers. They never clear a message. */
export function isModifier(key: string): boolean {
  return key === "Shift" || key === "Control" || key === "Alt" || key === "Meta" || key === "AltGraph";
}

/** The text an error shows: the program's sentence, or a plain fallback. */
export function errorText(error: unknown): string {
  if (typeof error === "string" && error.trim() !== "") return error;
  if (error instanceof Error && error.message.trim() !== "") return error.message;
  return "The action did not work.";
}
