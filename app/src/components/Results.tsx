import { useEffect, useRef } from "react";
import {
  visibleSections,
  type FileItem,
  type Item,
  type State,
  type View,
} from "../results";
import { PhotoTile } from "./PhotoTile";
import { Row } from "./Row";

/** A long query must not fill the message. */
function shortQuery(query: string): string {
  const chars = Array.from(query);
  return chars.length > 48 ? chars.slice(0, 47).join("") + "\u2026" : query;
}

export const LIST_ID = "results-list";

/** An id for an option that is safe in `aria-activedescendant` and stable for a key. */
export function optionId(key: string): string {
  let hash = 5381;
  for (let i = 0; i < key.length; i++) hash = ((hash * 33) ^ key.charCodeAt(i)) >>> 0;
  return `opt-${key.replace(/[^A-Za-z0-9_-]/g, "_").slice(0, 40)}-${hash.toString(36)}`;
}

interface Props {
  state: State;
  home: string | null;
  engineUp: boolean;
  /** While it is not up: it is there, and will answer soon. */
  engineStarting: boolean;
  /** How to start the engine when it is not running. Defaults to `spotcastd`. */
  engineCommand?: string;
  /** Tiles in a row of the photo grid, as drawn. */
  columns: number;
  /** Changes each time the launcher is shown; the grid is drawn again so pictures are asked afresh. */
  session: number;
  onSelect: (key: string) => void;
  onActivate: (key: string) => void;
  /** Right click on a row: select it and open its menu. */
  onMenu: (key: string) => void;
  onView: (view: View) => void;
}

function Header({ title, total, shown, view, onView }: {
  title: string;
  total: number;
  shown: number;
  view: View;
  onView: (view: View) => void;
}) {
  return (
    <div className="section-head" aria-hidden="true">
      <span>{title}</span>
      {shown < total && (
        <button
          type="button"
          tabIndex={-1}
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => onView(view)}
        >
          Show all {total}
        </button>
      )}
    </div>
  );
}

/** The list. Sections come in a fixed order, so rows that are on screen do not move. */
export function Results({
  state,
  home,
  engineUp,
  engineStarting,
  engineCommand,
  columns,
  session,
  onSelect,
  onActivate,
  onMenu,
  onView,
}: Props) {
  const box = useRef<HTMLDivElement>(null);
  const v = visibleSections(state.sections, state.view);
  const total = state.sections;
  const rows = v.apps.length + v.files.length + v.photos.length;
  const first = v.apps[0] ?? v.files[0] ?? v.photos[0];

  // Keep the selected row in view. The first row also shows the header above it.
  const active = state.pending ? null : state.selectedKey;
  useEffect(() => {
    const el = box.current;
    if (!el || active === null) return;
    if (first && first.key === active) {
      el.scrollTop = 0;
      return;
    }
    document.getElementById(optionId(active))?.scrollIntoView?.({ block: "nearest" });
  }, [active, first, state.generation]);

  const renderList = (items: Item[]) =>
    items.map((item) => (
      <Row
        key={item.key}
        item={item}
        id={optionId(item.key)}
        selected={item.key === state.selectedKey}
        home={home}
        onSelect={onSelect}
        onActivate={onActivate}
        onMenu={onMenu}
      />
    ));

  const showPhotosWait =
    state.photosSlow && !state.complete && v.photos.length === 0 && (state.view === "all" || state.view === "photos");
  const empty = !state.pending && state.complete && rows === 0;
  // Rows exist, but in a view other than the one chosen.
  const elsewhere = empty && state.view !== "all" && total.apps.length + total.files.length + total.photos.length > 0;

  return (
    <div className="results" ref={box}>
      {!engineUp && (
        <p className="notice" role="status">
          {engineStarting ? (
            "The search engine is starting. After a crash it checks its index first."
          ) : (
            <>
              The search engine is not running. Start it with <code>{engineCommand ?? "spotcastd"}</code>.
            </>
          )}
        </p>
      )}
      <div
        id={LIST_ID}
        role="listbox"
        aria-label="Results"
        className="list"
        hidden={!engineUp}
       
      >
        {v.apps.length > 0 && (
          <div role="group" aria-label="Apps">
            <Header title="Apps" total={total.apps.length} shown={v.apps.length} view="apps" onView={onView} />
            {renderList(v.apps)}
          </div>
        )}
        {v.files.length > 0 && (
          <div role="group" aria-label="Files">
            <Header title="Files" total={total.files.length} shown={v.files.length} view="files" onView={onView} />
            {renderList(v.files)}
          </div>
        )}
        {(v.photos.length > 0 || showPhotosWait) && (
          <div role="group" aria-label="Photos">
            <Header title="Photos" total={total.photos.length} shown={v.photos.length} view="photos" onView={onView} />
            {v.photos.length > 0 ? (
              <div
                key={session}
                className="grid"
                style={{ gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))` }}
              >
                {(v.photos as FileItem[]).map((item) => (
                  <PhotoTile
                    key={item.key}
                    item={item}
                    id={optionId(item.key)}
                    selected={item.key === state.selectedKey}
                    onSelect={onSelect}
                    onActivate={onActivate}
                    onMenu={onMenu}
                  />
                ))}
              </div>
            ) : (
              <p className="quiet">Looking through photos…</p>
            )}
          </div>
        )}
      </div>
      {engineUp && elsewhere && (
        <p className="notice">
          Nothing of this kind for “{shortQuery(state.query)}”. <kbd>Ctrl</kbd> <kbd>1</kbd> shows everything.
        </p>
      )}
      {engineUp && empty && !elsewhere && state.query.trim() !== "" && (
        <p className="notice">Nothing found for “{shortQuery(state.query)}”.</p>
      )}
      {engineUp && empty && !elsewhere && state.query.trim() === "" && (
        <p className="notice">Type to search files, photos and apps.</p>
      )}
    </div>
  );
}
