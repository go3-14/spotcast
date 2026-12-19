// The actions on the selected result: Enter or a double click, Ctrl+Enter, Ctrl+Shift+C, and
// the action menu (Ctrl+K or a right click). It listens in the capture phase, so a key it
// handles never reaches the list's keys. The menu acts on the item it was opened for, even
// when the results change meanwhile, and it closes when the user presses elsewhere, changes
// the view, or the launcher is shown again.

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
import { actionItemId, ACTION_MENU_ID } from "./components/ActionMenu";
import type { Item, View } from "./results";

/** How long "Path copied" stays in the footer. */
const COPIED_MS = 1500;
/** Controls that keep their own keys when they have the focus. */
export const CONTROLS = "button, input, select, textarea, a[href], [tabindex], [contenteditable]";

export interface MenuState {
  item: Item;
  active: number;
}

interface Args {
  backend: Backend;
  /** The selected result, or null while the results of the query have not come. */
  selected: Item | null;
  /** The result with this key now, or null while the query is pending. */
  findItem: (key: string) => Item | null;
  inputRef: RefObject<HTMLInputElement | null>;
  /** The view on screen. Changing it closes the menu. */
  view: View;
  /** False: no key acts, no menu opens, and an open menu closes (settings and first run). */
  enabled?: boolean;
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
  /** Opens the menu for the result under a right-clicked row, if it is still there. */
  openMenuForKey: (key: string) => void;
  /**
   * The launcher was shown again: the menu closes, the messages go, and an action still
   * waiting from before no longer blocks its item. The program shows the launcher again
   * before it reports a failure, so the error that comes with that failure is shown after it.
   */
  resetForShow: () => void;
}

/** Keys that repeat while held and must do their thing only once: Enter, and Ctrl+K, Ctrl+Shift+C. */
function repeats(event: KeyboardEvent): boolean {
  if (event.key === "Enter") return true;
  if (!event.ctrlKey) return false;
  const key = event.key.toLowerCase();
  return key === "k" || (event.shiftKey && key === "c");
}

export function useItemActions({
  backend,
  selected,
  findItem,
  inputRef,
  view,
  enabled = true,
}: Args): ItemActions {
  const [menu, setMenuState] = useState<MenuState | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  // The listeners read these, so they are kept in step with every change at once.
  const menuRef = useRef<MenuState | null>(null);
  const enabledRef = useRef(enabled);
  enabledRef.current = enabled;
  const live = useRef({ selected, findItem });
  live.current = { selected, findItem };
  const copiedTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  // Actions waiting for the program, by what they do: the value is the wait's number, so a
  // finished wait only clears its own entry.
  const waiting = useRef(new Map<string, number>());
  const waitCount = useRef(0);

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
      if (!enabledRef.current) return;
      const call = commandFor(item, action);
      if (call === null) return;
      const what = `${call.command}\u0000${JSON.stringify(call.args)}`;
      if (waiting.current.has(what)) return;
      const wait = ++waitCount.current;
      waiting.current.set(what, wait);
      const done = () => {
        if (waiting.current.get(what) === wait) waiting.current.delete(what);
      };
      setNotice(null);
      backend.act(call.command, call.args).then(
        () => {
          done();
          if (action !== "copy") return;
          setCopied(true);
          clearTimeout(copiedTimer.current);
          copiedTimer.current = setTimeout(() => setCopied(false), COPIED_MS);
        },
        (error: unknown) => {
          done();
          setNotice(errorText(error));
        },
      );
    },
    [backend],
  );

  const openMenu = useCallback(
    (item: Item) => {
      if (!enabledRef.current) return;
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

  const resetForShow = useCallback(() => {
    menuRef.current = null;
    setMenuState(null);
    setNotice(null);
    setCopied(false);
    clearTimeout(copiedTimer.current);
    waiting.current.clear();
  }, []);

  // Turning the actions off closes the menu; so does changing the view.
  useEffect(() => {
    if (!enabled) closeMenu(false);
  }, [enabled, closeMenu]);
  useEffect(() => {
    closeMenu(false);
  }, [view, closeMenu]);

  // A press outside the menu closes it. A right click on a row does that too, and then opens
  // the menu for that row.
  useEffect(() => {
    const onPress = (event: MouseEvent) => {
      if (menuRef.current === null) return;
      const target = event.target as Element | null;
      if (target?.closest?.(`#${ACTION_MENU_ID}`)) return;
      closeMenu(false);
    };
    window.addEventListener("mousedown", onPress, true);
    return () => window.removeEventListener("mousedown", onPress, true);
  }, [closeMenu]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!enabledRef.current) return;
      if (event.isComposing || event.keyCode === 229) return;
      // A focused button or field keeps its keys (Enter presses a button); the menu goes with them.
      const target = event.target;
      if (target instanceof Element && target !== inputRef.current && target.closest(CONTROLS) !== null) {
        closeMenu(false);
        return;
      }
      const stop = () => {
        event.preventDefault();
        event.stopPropagation();
      };
      // A held key does its thing once. The repeat is swallowed, so the list does not see it either.
      if (event.repeat && repeats(event)) {
        stop();
        return;
      }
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
          const action = actionsFor(current.item)[current.active];
          closeMenu(true);
          if (action) run(current.item, action.id);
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
  }, [closeMenu, inputRef, openMenu, run, runMenuItem, setMenu]);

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
    resetForShow,
  };
}
