import { useEffect, useState, type KeyboardEvent } from "react";
import { EngineError, type CommonFolder, type EngineApi } from "../engine";
import { expandPath } from "../folders";

/** Folders ticked when the welcome is first shown. Home is not, because it holds the others. */
const TICKED_BY_DEFAULT = ["Documents", "Pictures", "Downloads", "Desktop"];
const HOME = "Home";

function messageOf(error: unknown): string {
  if (error instanceof EngineError) return error.message;
  return "The search engine did not answer.";
}

interface Props {
  api: EngineApi;
  home: string | null;
  /** Start was pressed: the welcome stays on screen until every folder has been tried. */
  onStarting: () => void;
  /** Leave the welcome: all folders were added, or the user chose to continue to search. */
  onLeave: () => void;
}

/**
 * The first-run welcome, shown in place of the results while the engine has no folders and
 * the search box is empty. Nothing is indexed until "Start". Start tries every ticked folder,
 * even when one is refused. Added folders are unticked and locked, so a second Start sends only
 * the refused ones. Choosing home makes the other folders moot (the engine refuses folders inside
 * a folder already chosen), so they are greyed out.
 */
export function Welcome({ api, home, onStarting, onLeave }: Props) {
  const [suggested, setSuggested] = useState<CommonFolder[]>([]);
  const [ticked, setTicked] = useState<Record<string, boolean>>({});
  const [added, setAdded] = useState<Record<string, true>>({});
  const [extra, setExtra] = useState<string[]>([]);
  const [typed, setTyped] = useState("");
  const [typedError, setTypedError] = useState<string>();
  const [refused, setRefused] = useState<{ path: string; message: string }[]>([]);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let alive = true;
    void api.commonFolders().then((list) => {
      if (!alive) return;
      setSuggested(list);
      setTicked((old) => {
        const next = { ...old };
        for (const c of list) {
          if (!(c.path in next)) next[c.path] = c.name !== HOME && TICKED_BY_DEFAULT.includes(c.name);
        }
        return next;
      });
    });
    return () => {
      alive = false;
    };
  }, [api]);

  const homeFolder = suggested.find((c) => c.name === HOME);
  // With home ticked, the rest is greyed out and the custom field too.
  const homeTicked = homeFolder !== undefined && ticked[homeFolder.path] === true && added[homeFolder.path] !== true;

  const addTyped = () => {
    if (typed.trim() === "") return;
    const expanded = expandPath(typed, home);
    if ("error" in expanded) {
      setTypedError(expanded.error);
      return;
    }
    setTypedError(undefined);
    setTyped("");
    setExtra((list) => (list.includes(expanded.path) ? list : [...list, expanded.path]));
    setTicked((old) => ({ ...old, [expanded.path]: true }));
  };

  const chosen: string[] = homeFolder && homeTicked
    ? [homeFolder.path]
    : [...suggested.map((c) => c.path), ...extra].filter((path) => ticked[path] === true && added[path] !== true);
  const uniqueChosen = [...new Set(chosen)];

  const start = async () => {
    onStarting();
    setSaving(true);
    setRefused([]);
    const failed: { path: string; message: string }[] = [];
    // Every folder is tried, even after a refusal.
    for (const path of uniqueChosen) {
      try {
        await api.addFolder(path);
        setAdded((old) => ({ ...old, [path]: true }));
        setTicked((old) => ({ ...old, [path]: false }));
      } catch (e) {
        failed.push({ path, message: messageOf(e) });
      }
    }
    setSaving(false);
    setRefused(failed);
    if (failed.length === 0) onLeave();
  };

  const enterAdds = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
    event.preventDefault();
    addTyped();
  };

  return (
    <div className="welcome">
      <h2>Choose what to search</h2>
      <fieldset className="welcome-choices">
        <legend className="visually-hidden">Folders to search</legend>
        {suggested.map((c) => {
          const greyed = homeTicked && c !== homeFolder;
          const locked = added[c.path] === true;
          return (
            <label key={c.path} className={greyed ? "choice greyed" : "choice"}>
              <input
                type="checkbox"
                checked={ticked[c.path] === true}
                disabled={greyed || locked || saving}
                onChange={(e) => setTicked((old) => ({ ...old, [c.path]: e.target.checked }))}
              />
              <span>{c.name}</span>
              <span className="choice-path">{c.path}</span>
              {locked && <span className="quiet-text">Added</span>}
            </label>
          );
        })}
        {extra.map((path) => {
          const locked = added[path] === true;
          return (
            <label key={path} className={homeTicked ? "choice greyed" : "choice"}>
              <input
                type="checkbox"
                checked={ticked[path] === true}
                disabled={homeTicked || locked || saving}
                onChange={(e) => setTicked((old) => ({ ...old, [path]: e.target.checked }))}
              />
              <span className="choice-path">{path}</span>
              {locked && <span className="quiet-text">Added</span>}
            </label>
          );
        })}
      </fieldset>
      {homeTicked && (
        <p className="quiet-text">Home already includes the other folders, so only Home is searched.</p>
      )}
      <div className="add-row">
        <label htmlFor="welcome-path">Another folder</label>
        <input
          id="welcome-path"
          type="text"
          value={typed}
          disabled={homeTicked || saving}
          placeholder="~/Projects or /data/notes"
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => setTyped(e.target.value)}
          onKeyDown={enterAdds}
        />
        <button type="button" disabled={homeTicked || saving || typed.trim() === ""} onClick={addTyped}>
          Add
        </button>
      </div>
      {typedError && (
        <p className="field-error" role="alert">
          {typedError}
        </p>
      )}
      <div className="welcome-start">
        <button type="button" onClick={() => void start()} disabled={saving || uniqueChosen.length === 0}>
          {saving ? "Saving…" : "Start"}
        </button>
        {saving && (
          <span className="quiet-text" role="status">
            Looking through the folders…
          </span>
        )}
      </div>
      {refused.length > 0 && (
        <div className="welcome-refused" role="alert">
          <p className="field-error">These folders could not be added:</p>
          <ul className="plain-list">
            {refused.map((r) => (
              <li key={r.path} className="folder-row">
                <span className="folder-path">{r.path}</span>
                <span className="field-error">{r.message}</span>
              </li>
            ))}
          </ul>
          <button type="button" onClick={onLeave}>
            Continue to search
          </button>
        </div>
      )}
      <p className="privacy">Everything stays on this computer. Files are only read, never changed.</p>
    </div>
  );
}
