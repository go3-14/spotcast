import { useEffect, useState } from "react";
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
  /** Called after the first folder is added, so the page can show the results again. */
  onStarted: () => void;
}

/**
 * The first-run welcome, shown in place of the results while the engine has no folders and
 * the search box is empty. Nothing is indexed until "Start". Choosing home makes the other
 * folders moot (the engine refuses folders inside home), so they are greyed out.
 */
export function Welcome({ api, home, onStarted }: Props) {
  const [suggested, setSuggested] = useState<CommonFolder[]>([]);
  const [ticked, setTicked] = useState<Record<string, boolean>>({});
  const [extra, setExtra] = useState<string[]>([]);
  const [typed, setTyped] = useState("");
  const [typedError, setTypedError] = useState<string>();
  const [error, setError] = useState<string>();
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
  const homeTicked = homeFolder !== undefined && ticked[homeFolder.path] === true;

  const addTyped = () => {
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
    : [...suggested.map((c) => c.path), ...extra].filter((path) => ticked[path] === true);
  const uniqueChosen = [...new Set(chosen)];

  const start = async () => {
    setSaving(true);
    setError(undefined);
    try {
      for (const path of uniqueChosen) {
        await api.addFolder(path);
      }
      onStarted();
    } catch (e) {
      setError(messageOf(e));
      onStarted();
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="welcome">
      <h2>Choose what to search</h2>
      <fieldset className="welcome-choices">
        <legend className="visually-hidden">Folders to search</legend>
        {suggested.map((c) => {
          const greyed = homeTicked && c !== homeFolder;
          return (
            <label key={c.path} className={greyed ? "choice greyed" : "choice"}>
              <input
                type="checkbox"
                checked={ticked[c.path] === true}
                disabled={greyed || saving}
                onChange={(e) => setTicked((old) => ({ ...old, [c.path]: e.target.checked }))}
              />
              <span>{c.name}</span>
              <span className="choice-path">{c.path}</span>
            </label>
          );
        })}
        {extra.map((path) => (
          <label key={path} className={homeTicked ? "choice greyed" : "choice"}>
            <input
              type="checkbox"
              checked={ticked[path] === true}
              disabled={homeTicked || saving}
              onChange={(e) => setTicked((old) => ({ ...old, [path]: e.target.checked }))}
            />
            <span className="choice-path">{path}</span>
          </label>
        ))}
      </fieldset>
      {homeTicked && (
        <p className="quiet-text">
          Home already includes the other folders, so only Home is searched.
        </p>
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
      {error && (
        <p className="field-error" role="alert">
          {error}
        </p>
      )}
      <p className="privacy">Everything stays on this computer. Files are only read, never changed.</p>
    </div>
  );
}
