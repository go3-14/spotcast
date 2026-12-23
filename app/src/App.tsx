import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import type { Backend, EngineState } from "./backend";
import { ActionMenu } from "./components/ActionMenu";
import { Footer } from "./components/Footer";
import { PreviewPane } from "./components/PreviewPane";
import { Settings } from "./components/Settings";
import { Welcome } from "./components/Welcome";
import { EngineApi } from "./engine";
import { useLive } from "./useLive";
import { Results, optionId } from "./components/Results";
import { SearchBox } from "./components/SearchBox";
import { Tabs } from "./components/Tabs";
import { actionsFor, footerHints } from "./actions";
import { CONTROLS, useItemActions } from "./useItemActions";
import { gridColumns, paneOpenByDefault } from "./preview";
import "./actions.css";
import {
  VIEWS,
  counts,
  initialState,
  reduce,
  selectedItem,
  visibleItems,
  type Item,
  type Motion,
  type View,
} from "./results";

interface Props {
  backend: Backend;
  /** The user chose a result: Enter, or a double click. Not called for an older query's rows. */
  onActivate?: (item: Item) => void;
  /** The selected result changed (or nothing is selected). */
  onSelect?: (item: Item | null) => void;
}

/** A row is 44 px; the list shows about eight. */
const PAGE_ROWS = 8;
/** How long the rows of the previous query may stay while the new one has not answered. */
const STALE_MS = 80;
/** After this long without the model's answer, say that photos are being looked at. */
const SLOW_MS = 300;
/** Quiet time before the number of results is announced. */
const ANNOUNCE_MS = 500;

export function App({ backend, onActivate, onSelect }: Props) {
  const input = useRef<HTMLInputElement>(null);
  const [state, dispatch] = useReducer(reduce, initialState);
  const stateRef = useRef(state);
  stateRef.current = state;
  const [engineUp, setEngineUp] = useState(true);
  const [engineStarting, setEngineStarting] = useState(false);
  const [engineCommand, setEngineCommand] = useState<string | undefined>(undefined);
  const [home, setHome] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState("");
  // Whether the window is shown, as far as the page knows: it gets no event when the program hides it.
  const [visible, setVisible] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  // The welcome: held from Start until it is left, and gone once the user has left it this show.
  const [welcomeHeld, setWelcomeHeld] = useState(false);
  const [welcomeGone, setWelcomeGone] = useState(false);
  const settingsRef = useRef(false);
  const welcomeRef = useRef(false);
  settingsRef.current = settingsOpen;
  const returnFocus = useRef(false);
  const api = useMemo(() => new EngineApi(backend), [backend]);
  const live = useLive(api, visible);
  // First run: the engine is up, has no folders, and the search box is empty. The welcome
  // stays mounted while it is held, but a typed query always shows results.
  // The welcome stays mounted while it is wanted; a typed query only hides it.
  const welcomeWanted =
    welcomeHeld || (!welcomeGone && engineUp && live.status !== null && live.status.folders === 0);
  const welcome = welcomeWanted && state.query.trim() === "";
  welcomeRef.current = welcome;
  const selected = state.pending ? null : selectedItem(state);
  const items = useItemActions({
    backend,
    selected,
    findItem: (key) =>
      stateRef.current.pending
        ? null
        : (visibleItems(stateRef.current).find((item) => item.key === key) ?? null),
    inputRef: input,
    view: state.view,
    enabled: !settingsOpen && !welcome,
  });
  const { activate, clearNotice, openMenuForKey, resetForShow } = items;
  const generation = useRef(0);
  const composing = useRef(false);
  const started = useRef(new Map<number, number>());
  // Whether the preview pane is open, once the user chose; null while it follows the selection.
  const [paneChoice, setPaneChoice] = useState<boolean | null>(null);
  // Counts the times the launcher was shown, so the photo grid asks for its pictures afresh.
  const [shownCount, setShownCount] = useState(0);

  const search = useCallback(
    (query: string) => {
      const g = ++generation.current;
      started.current.set(g, performance.now());
      dispatch({ type: "query", query, generation: g });
      void backend.search(query, g);
    },
    [backend],
  );

  useEffect(() => {
    let stop: (() => void) | undefined;
    let cancelled = false;

    // The program must hear that the page is ready only after the page listens for the
    // show event. Otherwise the first show could be missed.
    void backend
      .onShown(() => {
        setVisible(true);
        setWelcomeGone(false);
        resetForShow();
        // A view left from last time would hide results, such as apps, for no visible reason.
        dispatch({ type: "view", view: "all" });
        setShownCount((n) => n + 1);
        // Settings cannot keep the focus while hidden: close them, and the input takes it after.
        if (settingsRef.current) {
          returnFocus.current = true;
          setSettingsOpen(false);
        } else {
          input.current?.focus();
          input.current?.select();
        }
        // Files may have changed while the launcher was hidden.
        search(input.current?.value ?? "");
        // The frame after the next one is the first that holds the window as shown.
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            void backend.painted();
          });
        });
      })
      .then((unlisten) => {
        if (cancelled) {
          unlisten();
          return;
        }
        stop = unlisten;
        return backend.pageReady();
      });

    return () => {
      cancelled = true;
      stop?.();
    };
  }, [backend, search, resetForShow]);

  useEffect(() => {
    const onVisibility = () => setVisible(!document.hidden);
    const onBlur = () => setVisible(false);
    const onFocus = () => setVisible(true);
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("blur", onBlur);
    window.addEventListener("focus", onFocus);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("focus", onFocus);
    };
  }, []);

  const openSettings = useCallback(() => {
    returnFocus.current = false;
    setSettingsOpen(true);
  }, []);
  const closeSettings = useCallback(() => {
    returnFocus.current = true;
    setSettingsOpen(false);
  }, []);
  // The input is shown again after the settings close, so it can take the focus then.
  useEffect(() => {
    if (settingsOpen || !returnFocus.current) return;
    returnFocus.current = false;
    input.current?.focus();
    input.current?.select();
  }, [settingsOpen]);

  // Replies and engine state from the program. The reducer drops replies of older queries.
  useEffect(() => {
    const stops: (() => void)[] = [];
    let cancelled = false;
    const keep = (promise: Promise<() => void>) =>
      void promise.then((unlisten) => (cancelled ? unlisten() : stops.push(unlisten)));
    keep(backend.onResults((reply) => dispatch({ type: "reply", reply })));
    const engineIs = (s: EngineState) => {
      setEngineUp(s.connected);
      setEngineStarting(s.starting === true);
      setEngineCommand(s.command);
    };
    keep(backend.onEngineState(engineIs));
    void backend.engineState().then((s) => !cancelled && engineIs(s));
    void backend.home().then((h) => !cancelled && setHome(h));
    // The most used apps are there before the first key.
    search(input.current?.value ?? "");
    return () => {
      cancelled = true;
      stops.forEach((s) => s());
    };
  }, [backend, search]);

  // Timers of the newest query: stop showing old rows, and say photos are being looked at.
  useEffect(() => {
    if (state.generation === 0) return;
    const g = state.generation;
    const expire = setTimeout(() => dispatch({ type: "expire", generation: g }), STALE_MS);
    const slow = setTimeout(() => dispatch({ type: "slow", generation: g }), SLOW_MS);
    return () => {
      clearTimeout(expire);
      clearTimeout(slow);
    };
  }, [state.generation]);

  // Tell the program how long the first results took to appear.
  useEffect(() => {
    if (state.pending) return;
    const g = state.generation;
    const begin = started.current.get(g);
    if (begin === undefined) return;
    started.current.delete(g);
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        void backend.resultsPainted(g, performance.now() - begin);
      });
    });
  }, [backend, state.pending, state.generation]);

  // The seam for what comes next: opening an item. Never while the welcome is on screen, and
  // an app is never started from it either.
  useEffect(() => {
    if (!state.toActivate) return;
    if (!welcomeRef.current) {
      if (onActivate) onActivate(state.toActivate);
      else activate(state.toActivate);
    }
    dispatch({ type: "activated" });
  }, [state.toActivate, onActivate, activate]);

  const selectedKey = selected?.key ?? null;
  const paneOpen = paneChoice ?? paneOpenByDefault(selected, state.view);
  const columns = gridColumns(paneOpen);
  // The key handler reads these as they are drawn.
  const paneRef = useRef(paneOpen);
  paneRef.current = paneOpen;
  const columnsRef = useRef(columns);
  columnsRef.current = columns;
  const lastSelected = useRef<string | null>(null);
  useEffect(() => {
    if (lastSelected.current === selectedKey) return;
    lastSelected.current = selectedKey;
    onSelect?.(selected);
  }, [selectedKey, selected, onSelect]);

  // "12 results", once, when the search is complete and nothing has changed for a while.
  const total = counts(state.sections).all;
  useEffect(() => {
    setAnnouncement("");
    if (state.pending || !state.complete) return;
    const timer = setTimeout(
      () => setAnnouncement(total === 0 ? "No results" : total === 1 ? "1 result" : `${total} results`),
      ANNOUNCE_MS,
    );
    return () => clearTimeout(timer);
  }, [state.pending, state.complete, state.generation, total]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.isComposing || event.keyCode === 229 || composing.current) return;
      const s = stateRef.current;
      if (event.key === "Escape") {
        event.preventDefault();
        if (settingsRef.current) return closeSettings();
        dispatch({ type: "hide" });
        setVisible(false);
        void backend.hide();
        return;
      }
      if (event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey && event.key === ",") {
        event.preventDefault();
        return openSettings();
      }
      // With settings open, the results keys do nothing.
      if (settingsRef.current) return;
      const plain = !event.ctrlKey && !event.altKey && !event.metaKey;
      const ctrl = event.ctrlKey && !event.altKey && !event.metaKey;
      // Result keys act only where the search box has the focus (or nothing does). Other controls
      // keep their own keys: Enter presses a button, arrows move in a list.
      // A focused control keeps its own keys. The search box, and nothing focusable, get these.
      const target = event.target;
      const onControl =
        target instanceof Element && target !== input.current && target.closest(CONTROLS) !== null;
      const resultKeys = !onControl && !welcomeRef.current;
      const move = (motion: Motion) => {
        event.preventDefault();
        dispatch({ type: "move", motion, page: PAGE_ROWS, columns: columnsRef.current });
      };
      const show = (view: View) => {
        event.preventDefault();
        dispatch({ type: "view", view });
      };
      const key = event.key;
      // The view keys work wherever the focus is.
      if (ctrl && key >= "1" && key <= "4") return show(VIEWS[Number(key) - 1] ?? "all");
      if (ctrl && key === "Tab") {
        const at = VIEWS.indexOf(s.view);
        const step = event.shiftKey ? -1 : 1;
        return show(VIEWS[(at + step + VIEWS.length) % VIEWS.length] ?? "all");
      }
      if (!resultKeys) return;
      if (plain && key === "ArrowDown") return move("down");
      if (plain && key === "ArrowUp") return move("up");
      if (plain && key === "PageDown") return move("pageDown");
      if (plain && key === "PageUp") return move("pageUp");
      if (ctrl && !event.shiftKey && key.toLowerCase() === "n") return move("down");
      if (ctrl && !event.shiftKey && key.toLowerCase() === "p") return move("up");
      if (ctrl && key === "Home") return move("home");
      if (ctrl && key === "End") return move("end");
      if (plain && !event.shiftKey && (key === "ArrowLeft" || key === "ArrowRight")) {
        // In the grid the arrows move; in a list they keep moving the caret.
        const item = selectedItem(s);
        if (!s.pending && item?.kind === "photo") return move(key === "ArrowLeft" ? "left" : "right");
        return;
      }
      if (key === "Enter" && !event.ctrlKey && !event.altKey && !event.metaKey) {
        event.preventDefault();
        dispatch({ type: "enter" });
        return;
      }
      if (ctrl && !event.shiftKey && key.toLowerCase() === "i") {
        event.preventDefault();
        setPaneChoice(!paneRef.current);
        return;
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [backend, openSettings, closeSettings]);

  const onSelectRow = useCallback(
    (key: string) => {
      dispatch({ type: "select", key });
      clearNotice();
    },
    [clearNotice],
  );
  const onMenuRow = useCallback(
    (key: string) => {
      dispatch({ type: "select", key });
      openMenuForKey(key);
    },
    [openMenuForKey],
  );
  const onActivateRow = useCallback((key: string) => {
    dispatch({ type: "select", key });
    dispatch({ type: "enter" });
  }, []);
  const onView = useCallback((view: View) => dispatch({ type: "view", view }), []);
  const leaveWelcome = useCallback(() => {
    setWelcomeHeld(false);
    setWelcomeGone(true);
    // The button that was pressed is gone; the next thing is to type.
    input.current?.focus();
    live.refresh();
  }, [live.refresh]);

  const rows = visibleItems(state).length;
  const resultsShown = !welcome && !settingsOpen;
  return (
    <main className="panel">
      <div hidden={settingsOpen}>
        <SearchBox
          inputRef={input}
          onQuery={search}
          onComposing={(c) => (composing.current = c)}
          activeId={items.activeMenuId ?? (selectedKey && !welcome ? optionId(selectedKey) : undefined)}
          expanded={engineUp && rows > 0 && !welcome}
        />
      </div>
      {settingsOpen && <Settings api={api} home={home} live={live} onClose={closeSettings} />}
      {welcomeWanted && (
        <div className="body" hidden={!welcome || settingsOpen}>
          <Welcome api={api} home={home} onStarting={() => setWelcomeHeld(true)} onLeave={leaveWelcome} />
        </div>
      )}
      <div className="body" hidden={!resultsShown}>
        <Tabs view={state.view} counts={counts(state.sections)} onView={onView} />
        <div className="split">
          <Results
            state={state}
            home={home}
            engineUp={engineUp}
            engineStarting={engineStarting}
            engineCommand={engineCommand}
            columns={columns}
            session={shownCount}
            onSelect={onSelectRow}
            onActivate={onActivateRow}
            onMenu={onMenuRow}
            onView={onView}
          />
          {paneOpen && resultsShown && <PreviewPane backend={backend} item={selected} home={home} />}
        </div>
      </div>
      <div className="visually-hidden" role="status" aria-live="polite">
        {announcement}
      </div>
      {items.menu && (
        <ActionMenu items={actionsFor(items.menu.item)} active={items.menu.active} onRun={items.runMenuItem} />
      )}
      {items.notice && (
        <p className="action-alert" role="alert">
          {items.notice}
        </p>
      )}
      <Footer
        hints={settingsOpen ? "Esc back" : footerHints(welcome ? null : selected)}
        notice={items.copied ? "Path copied" : null}
        status={live.status}
        settings={live.settings}
        settingsOpen={settingsOpen}
        onSettings={settingsOpen ? closeSettings : openSettings}
      />
    </main>
  );
}
