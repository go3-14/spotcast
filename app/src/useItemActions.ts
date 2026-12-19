// The actions on the selected result: Enter or a double click, Ctrl+Enter, Ctrl+Shift+C, and
// the action menu (Ctrl+K or a right click). It listens in the capture phase, so a key it
// handles never reaches the list's keys. The menu acts on the item it was opened for, even
// when the results change meanwhile.

import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import {
  actionsFor,
  commandFor,
  errorText,
  isModifier,
  typesText,
  type ActionId,
} from "./actions";
import type { Backend } from "./backend";
import type { Item } from "./results";
import { actionItemId } from "./components/ActionMenu";

/** How long "Path copied" stays in the footer. */
const COPIED_MS = 1500;

export interface MenuState {
  item: Item;
  active: number;
}

interface Args {
  backend: Backend;
  /** The selected result, or null while the results of the query have not come. */
  selected: Item | null;
  /** The result with this key now, for a right click. */
  findItem: (key: string) => Item | null;
  inputRef: RefObject<HTMLInputElement | null>;
}

export interface ItemActions {
  menu: MenuState | null;
  /** The menu's active item's id, for the input's `aria-activedescendant`. */
  activeMenuId: string | undefined;
  /** An error to show above the footer, cleared by the next key press or selection. */
  notice: string | null;
  copied: boolean;
  /** Runs the action Enter stands for: launch an app, open a file. */
  activate: (item: Item) => void;
  /** Runs one action. Used by the menu items and by the right-click path. */
  run: (item: Item, action: ActionId) => void;
  openMenu: (item: Item) => void;
  /** Forgets the error, for a selection made with the mouse. */
  clearNotice: () => void;
  runMenuItem: (index: number) => void;
  /** The result under a right-clicked row, if it is still there. */
  openMenuForKey: (key: string) => void;
}

export function useItemActions({ backend, selected, findItem, inputRef }: Args): ItemActions {
  const [menu, setMenuState] = useState<MenuState | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  // The listener reads these, so they are kept in step with every change at once.
  const menuRef = useRef<MenuState | null>(null);
  const live = useRef({ selected, findItem });
  live.current = { selected, findItem };
  const copiedTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const setMenu = useCallback((next: MenuState | null) => {
    menuRef.current = next;
    setMenuState(next);
  }, []);

  const closeMenu = useCallback(
    (focusInput: boolean) => {
      if (menuRef.current === null) return;
      setMenu(null);
      if (focusInput) inputRef.current?.focus();
    },
    [inputRef, setMenu],
  );

  const run = useCallback(
    (item: Item, action: ActionId) => {
      const call = commandFor(item, action);
      if (call === null) return;
      setNotice(null);
      backend.act(call.command, call.args).then(
        () => {
          if (action !== "copy") return;
          setCopied(true);
          clearTimeout(copiedTimer.current);
          copiedTimer.current = setTimeout(() => setCopied(false), COPIED_MS);
        },
        (error: unknown) => setNotice(errorText(error)),
      );
    },
    [backend],
  );

  const openMenu = useCallback(
    (item: Item) => {
      setMenu({ item, active: 0 });
    },
    [setMenu],
  );

  const runMenuItem = useCallback(
    (index: number) => {
      const current = menuRef.current;
      if (current === null) return;
      const action = actionsFor(current.item)[index];
      closeMenu(true);
      if (action) run(current.item, action.id);
    },
    [closeMenu, run],
  );

  const activate = useCallback((item: Item) => run(item, "open"), [run]);

  const openMenuForKey = useCallback(
    (key: string) => {
      const item = live.current.findItem(key);
      if (item) openMenu(item);
    },
    [openMenu],
  );

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.isComposing || event.keyCode === 229) return;
      const stop = () => {
        event.preventDefault();
        event.stopPropagation();
      };
      const plain = !event.ctrlKey && !event.altKey && !event.metaKey;
      const current = menuRef.current;
      if (!isModifier(event.key)) setNotice(null);

      if (current !== null) {
        const count = actionsFor(current.item).length;
        if (event.key === "Escape") {
          stop();
          closeMenu(true);
          return;
        }
        if (plain && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
          stop();
          const step = event.key === "ArrowDown" ? 1 : -1;
          const active = Math.max(0, Math.min(count - 1, current.active + step));
          setMenu({ ...current, active });
          return;
        }
        if (plain && event.key === "Enter") {
          stop();
          runMenuItem(current.active);
          return;
        }
        if (event.ctrlKey && !event.shiftKey && !event.altKey && !event.metaKey && event.key.toLowerCase() === "k") {
          stop();
          closeMenu(true);
          return;
        }
        if (typesText(event)) {
          // The key goes on to the input; the menu is gone.
          closeMenu(false);
          setNotice(null);
        }
        return;
      }

      const selected = live.current.selected;
      if (event.ctrlKey && !event.altKey && !event.metaKey) {
        const key = event.key.toLowerCase();
        if (!event.shiftKey && event.key === "Enter") {
          if (selected) {
            stop();
            run(selected, "reveal");
          }
        } else if (event.shiftKey && key === "c") {
          if (selected && selected.kind !== "app") {
            stop();
            run(selected, "copy");
          }
        } else if (!event.shiftKey && key === "k") {
          if (selected) {
            stop();
            openMenu(selected);
          }
        }
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      clearTimeout(copiedTimer.current);
    };
  }, [closeMenu, openMenu, run, runMenuItem, setMenu]);

  const clearNotice = useCallback(() => setNotice(null), []);
  const activeAction = menu ? actionsFor(menu.item)[menu.active] : undefined;

  return {
    menu,
    activeMenuId: activeAction ? actionItemId(activeAction.id) : undefined,
    notice,
    copied,
    activate,
    run,
    openMenu,
    clearNotice,
    runMenuItem,
    openMenuForKey,
  };
}
