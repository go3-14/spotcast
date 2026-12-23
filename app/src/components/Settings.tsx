import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { EngineError, type CommonFolder, type EngineApi, type Failure, type Folder } from "../engine";
import { expandPath, folderStateWords } from "../folders";
import { SettingsStore } from "../settingsStore";
import { formatCount, formatSeconds, indexSizeText, MIN_INDEX_MB, parseIndexLimit, secondsLeft } from "../status";
import type { Live } from "../useLive";
import "../settings.css";

/** The engine's own words for a refusal. Anything else says the engine did not answer. */
function messageOf(error: unknown): string {
  if (error instanceof EngineError) return error.message;
  return typeof error === "string" ? error : "The search engine did not answer.";
}

const BATTERY: { value: string; label: string }[] = [
  { value: "slow", label: "Slow down" },
  { value: "pause", label: "Pause" },
  { value: "normal", label: "Carry on" },
];

interface Props {
  api: EngineApi;
  home: string | null;
  live: Live;
  onClose: () => void;
}

/** Enter in a field does what its Add button does. */
function enterAdds(event: KeyboardEvent<HTMLInputElement>, add: () => void) {
  if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
  event.preventDefault();
  add();
}

/** Errors next to the field they belong to. */
function FieldError({ message }: { message?: string }) {
  if (!message) return null;
  return (
    <p className="field-error" role="alert">
      {message}
    </p>
  );
}

/**
 * A model that is not installed yet: what it is for, and the command that gets it. The command
 * can be copied; if the clipboard refuses, the command is selected instead.
 */
function ModelNote({ command, children }: { command: string; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const [copied, setCopied] = useState(false);
  const [copyNote, setCopyNote] = useState<string>();

  // "Copied" only after the clipboard said so. Otherwise the command is selected for Ctrl+C.
  const selectCommand = () => {
    setCopied(false);
    const el = box.current?.querySelector("code");
    if (el) {
      const range = document.createRange();
      range.selectNodeContents(el);
      const selection = window.getSelection();
      selection?.removeAllRanges();
      selection?.addRange(range);
    }
    setCopyNote("Copying did not work here. The command is selected: press Ctrl+C to copy it.");
  };
  const copyCommand = () => {
    const clipboard = typeof navigator !== "undefined" ? navigator.clipboard : undefined;
    if (!clipboard) {
      selectCommand();
      return;
    }
    clipboard.writeText(command).then(
      () => {
        setCopyNote(undefined);
        setCopied(true);
      },
      () => selectCommand(),
    );
  };

  return (
    <div className="model-note" ref={box}>
      <p>{children}</p>
      <button type="button" onClick={copyCommand}>
        {copied ? "Copied" : "Copy command"}
      </button>
      {copyNote && (
        <p className="copy-note" role="status">
          {copyNote}
        </p>
      )}
    </div>
  );
}

function Switch({
  id,
  label,
  checked,
  disabled,
  onToggle,
}: {
  id: string;
  label: string;
  checked: boolean;
  disabled: boolean;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      id={id}
      aria-checked={checked}
      className="switch"
      disabled={disabled}
      onClick={onToggle}
    >
      <span className="switch-knob" aria-hidden="true" />
      <span className="switch-label">{label}</span>
    </button>
  );
}

/**
 * The settings view. It replaces the results while open. Escape is handled by the page, which
 * calls `onClose`. The heading takes the focus when it opens.
 */
export function Settings({ api, home, live, onClose }: Props) {
  const heading = useRef<HTMLHeadingElement>(null);
  const store = useMemo(() => new SettingsStore(api, live.refresh), [api, live.refresh]);
  const view = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const s = view.settings;

  useEffect(() => {
    heading.current?.focus();
    void store.load();
  }, [store]);

  // Folders: the list is the engine's, the suggestions are the folders that exist here.
  const [folders, setFolders] = useState<Folder[] | null>(null);
  const [folderError, setFolderError] = useState<string>();
  const [folderBusy, setFolderBusy] = useState(false);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [typedFolder, setTypedFolder] = useState("");
  const [suggested, setSuggested] = useState<CommonFolder[]>([]);

  const loadFolders = useCallback(async () => {
    try {
      setFolders(await api.folders());
      setFolderError(undefined);
    } catch (error) {
      setFolderError(messageOf(error));
    }
  }, [api]);

  useEffect(() => {
    void loadFolders();
    void api.commonFolders().then(setSuggested);
  }, [api, loadFolders]);

  // Text in pictures, per folder. The old state stays until the engine has confirmed the change.
  const [readBusy, setReadBusy] = useState<string | null>(null);
  const setReadImages = async (path: string, on: boolean) => {
    setReadBusy(path);
    setFolderError(undefined);
    try {
      await api.setReadImages(path, on);
      await loadFolders();
      live.refresh();
    } catch (error) {
      setFolderError(messageOf(error));
    } finally {
      setReadBusy(null);
    }
  };

  const addFolder = async (path: string) => {
    setFolderBusy(true);
    setFolderError(undefined);
    try {
      await api.addFolder(path);
      setTypedFolder("");
      await loadFolders();
      live.refresh();
    } catch (error) {
      setFolderError(messageOf(error));
    } finally {
      setFolderBusy(false);
    }
  };

  const addTyped = () => {
    if (typedFolder.trim() === "") return;
    const expanded = expandPath(typedFolder, home);
    if ("error" in expanded) {
      setFolderError(expanded.error);
      return;
    }
    void addFolder(expanded.path);
  };

  const removeFolder = async (path: string) => {
    setConfirming(null);
    setFolderError(undefined);
    try {
      await api.removeFolder(path);
      await loadFolders();
      live.refresh();
    } catch (error) {
      setFolderError(messageOf(error));
    }
  };

  // The reader is needed while scans are read (contents on), and while pictures are too (photos
  // on as well). With photos off, the engine counts only scans, so the note follows the count.
  const ocrMissing =
    (live.status?.image_text?.folders ?? 0) > 0 &&
    live.status?.image_text?.model === "missing" &&
    !!s?.contents &&
    (!!s?.photos || (live.status?.image_text?.waiting ?? 0) > 0);

  const chosen = new Set((folders ?? []).map((f) => f.path));
  const notChosen = suggested.filter((c) => !chosen.has(c.path));

  // Excluded folders. The form only checks that a path is written as a path; the engine decides the rest.
  const [typedExcluded, setTypedExcluded] = useState("");
  const [excludedFormError, setExcludedFormError] = useState<string>();

  // The index size limit. The engine checks the number too; the form says it first.
  const [typedLimit, setTypedLimit] = useState("");
  const [limitError, setLimitError] = useState<string>();
  const setLimit = () => {
    const mb = parseIndexLimit(typedLimit);
    if (mb === null) {
      setLimitError(`Type a whole number of megabytes, at least ${MIN_INDEX_MB}.`);
      return;
    }
    setLimitError(undefined);
    setTypedLimit("");
    store.changeIndexLimit(mb);
  };
  const addExcluded = () => {
    if (typedExcluded.trim() === "") return;
    const expanded = expandPath(typedExcluded, home);
    if ("error" in expanded) {
      setExcludedFormError(expanded.error);
      return;
    }
    const path = expanded.path;
    setExcludedFormError(undefined);
    setTypedExcluded("");
    store.editExcluded((list) => (list.includes(path) ? list : [...list, path]));
  };

  // Progress and failures.
  const [progressError, setProgressError] = useState<string>();
  const [failures, setFailures] = useState<Failure[] | null>(null);
  const [failureError, setFailureError] = useState<string>();
  const st = live.status;

  const togglePause = async () => {
    setProgressError(undefined);
    try {
      if (st?.paused) await api.resume();
      else await api.pause();
      live.refresh();
    } catch (error) {
      setProgressError(messageOf(error));
    }
  };

  const showFailures = async () => {
    if (failures !== null) {
      setFailures(null);
      return;
    }
    setFailureError(undefined);
    try {
      setFailures(await api.failures());
    } catch (error) {
      setFailureError(messageOf(error));
    }
  };

  const retryFailed = async () => {
    setFailureError(undefined);
    try {
      await api.retryFailed();
      live.refresh();
      if (failures !== null) setFailures(await api.failures());
    } catch (error) {
      setFailureError(messageOf(error));
    }
  };

  const left = st ? st.progress.text.left + st.progress.photos.left : 0;
  const timeLeft = st ? secondsLeft(st) : undefined;

  return (
    <div className="settings">
      <header className="settings-head">
        <h2 tabIndex={-1} ref={heading}>
          Settings
        </h2>
        <button type="button" className="settings-back" onClick={onClose}>
          Back to search
        </button>
      </header>

      <FieldError message={view.errors.load} />

      <section className="settings-section" aria-labelledby="settings-folders">
        <h3 id="settings-folders">Folders</h3>
        {folders !== null && folders.length === 0 && <p className="quiet-text">No folders yet.</p>}
        <ul className="plain-list">
          {(folders ?? []).map((folder) => (
            <li key={folder.id} className="folder-row">
              <span className="folder-path" title={folder.path}>{folder.path}</span>
              <span className="folder-state">{folderStateWords(folder.state)}</span>
              <label className="read-images">
                <input
                  type="checkbox"
                  checked={folder.read_images === true}
                  disabled={readBusy === folder.path}
                  aria-label={`Read text in pictures and scans in ${folder.path}`}
                  onChange={(e) => void setReadImages(folder.path, e.target.checked)}
                />
                Read text in pictures and scans
              </label>
              {confirming === folder.path ? (
                <span className="confirm">
                  <span>Stop searching this folder? Your files are not touched.</span>
                  <button type="button" onClick={() => void removeFolder(folder.path)}>
                    Stop searching
                  </button>
                  <button type="button" onClick={() => setConfirming(null)}>
                    Keep it
                  </button>
                </span>
              ) : (
                <button
                  type="button"
                  aria-label={`Remove ${folder.path}`}
                  onClick={() => setConfirming(folder.path)}
                >
                  Remove
                </button>
              )}
            </li>
          ))}
        </ul>
        {(folders ?? []).length > 0 && (
          <p className="quiet-text">
            Text in pictures and scans is read on this computer. Switching this off removes the text already read.
          </p>
        )}
        {ocrMissing && (
          <ModelNote command="spotcast ocr setup">
            Reading text in pictures and scans needs a reader, which is not installed. Run <code>spotcast ocr setup</code> in a terminal.
          </ModelNote>
        )}
        <div className="add-row">
          <label htmlFor="settings-add-folder">Folder to search</label>
          <input
            id="settings-add-folder"
            type="text"
            value={typedFolder}
            placeholder="~/Documents or /data/notes"
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => setTypedFolder(e.target.value)}
            onKeyDown={(e) => enterAdds(e, addTyped)}
          />
          <button
            type="button"
            aria-label="Add folder to search"
            onClick={addTyped}
            disabled={folderBusy || typedFolder.trim() === ""}
          >
            {folderBusy ? "Adding…" : "Add"}
          </button>
        </div>
        {notChosen.length > 0 && (
          <div className="suggest">
            <span className="quiet-text">Suggested:</span>
            {notChosen.map((c) => (
              <button key={c.path} type="button" disabled={folderBusy} onClick={() => void addFolder(c.path)}>
                Add {c.name}
              </button>
            ))}
          </div>
        )}
        <FieldError message={folderError} />
      </section>

      <div className="settings-section">
      <fieldset className="settings-group">
        <legend>What to index</legend>
        <Switch
          id="switch-contents"
          label="Text inside files"
          checked={s?.contents ?? false}
          disabled={!s}
          onToggle={() => s && store.change("contents", !s.contents)}
        />
        <FieldError message={view.errors.contents} />
        <Switch
          id="switch-photos"
          label="Photos by description"
          checked={s?.photos ?? false}
          disabled={!s}
          onToggle={() => s && store.change("photos", !s.photos)}
        />
        <FieldError message={view.errors.photos} />
        {st?.photos.model === "missing" && (
          <ModelNote command="spotcast photos setup">
            Photos by description need a one-time download of about 690 MB. Run <code>spotcast photos setup</code> in a
            terminal.
          </ModelNote>
        )}
      </fieldset>
      </div>

      <section className="settings-section" aria-labelledby="settings-excluded">
        <h3 id="settings-excluded">Excluded folders</h3>
        <p className="quiet-text">Folders inside a searched folder that are left out.</p>
        {view.saving && (
          <p className="saving" role="status">
            Saving…
          </p>
        )}
        <ul className="plain-list">
          {(s?.excluded ?? []).map((path) => (
            <li key={path} className="folder-row">
              <span className="folder-path" title={path}>{path}</span>
              <button
                type="button"
                aria-label={`Stop excluding ${path}`}
                onClick={() => store.editExcluded((list) => list.filter((p) => p !== path))}
              >
                Remove
              </button>
            </li>
          ))}
        </ul>
        <div className="add-row">
          <label htmlFor="settings-add-excluded">Folder to leave out</label>
          <input
            id="settings-add-excluded"
            type="text"
            value={typedExcluded}
            placeholder="~/Documents/cache"
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => setTypedExcluded(e.target.value)}
            onKeyDown={(e) => enterAdds(e, addExcluded)}
          />
          <button
            type="button"
            aria-label="Add folder to leave out"
            onClick={addExcluded}
            disabled={!s || typedExcluded.trim() === ""}
          >
            Add
          </button>
        </div>
        <FieldError message={excludedFormError ?? view.errors.excluded} />
      </section>

      <div className="settings-section">
      <fieldset className="settings-group">
        <legend>On battery</legend>
        {BATTERY.map((option) => (
          <label key={option.value} className="radio">
            <input
              type="radio"
              name="battery"
              value={option.value}
              checked={s?.battery === option.value}
              disabled={!s}
              onChange={() => store.change("battery", option.value)}
            />
            {option.label}
          </label>
        ))}
        <FieldError message={view.errors.battery} />
      </fieldset>
      </div>

      <section className="settings-section" aria-labelledby="settings-index">
        <h3 id="settings-index">Index size</h3>
        <p className="quiet-text">{indexSizeText(st?.index) || "The size of the index is not known yet."}</p>
        <p className="quiet-text">
          Only the index counts: not the models, the log or the write-ahead file. At the limit, new text, pictures and
          scans are no longer read, and new files are still found by name. Nothing is deleted to make room.
        </p>
        <div className="add-row">
          <label htmlFor="settings-index-limit">Limit in megabytes</label>
          <input
            id="settings-index-limit"
            type="text"
            inputMode="numeric"
            value={typedLimit}
            placeholder="e.g. 2000"
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => setTypedLimit(e.target.value)}
            onKeyDown={(e) => enterAdds(e, setLimit)}
          />
          <button type="button" onClick={setLimit} disabled={!s || typedLimit.trim() === ""}>
            Set limit
          </button>
          {s?.max_index_mb != null && (
            <button type="button" onClick={() => store.changeIndexLimit(null)} disabled={!s}>
              No limit
            </button>
          )}
        </div>
        <FieldError message={limitError ?? view.errors.max_index_mb} />
      </section>

      <section className="settings-section" aria-labelledby="settings-progress">
        <h3 id="settings-progress">Progress</h3>
        {st ? (
          <>
            <p>
              Text: {formatCount(st.progress.text.done)} done, {formatCount(st.progress.text.left)} left
            </p>
            <p>
              Photos: {formatCount(st.progress.photos.done)} done, {formatCount(st.progress.photos.left)} left
            </p>
            {left > 0 && timeLeft !== undefined && <p>Time left: {formatSeconds(timeLeft)}</p>}
            <div className="inline-actions">
              <button type="button" onClick={() => void togglePause()}>
                {st.paused ? "Resume" : "Pause"}
              </button>
            </div>
            <FieldError message={progressError} />
            {st.problems.map((problem) => (
              <p key={problem} className="quiet-text">
                {problem}
              </p>
            ))}
            <p>
              Unreadable files: {formatCount(st.failed)}{" "}
              {st.failed > 0 && (
                <>
                  <button type="button" onClick={() => void showFailures()}>
                    {failures === null ? "Show" : "Hide"}
                  </button>{" "}
                  <button type="button" onClick={() => void retryFailed()}>
                    Try again
                  </button>
                </>
              )}
            </p>
            {failures !== null && (
              <ul className="plain-list failures">
                {failures.length === 0 && <li className="quiet-text">None now.</li>}
                {failures.map((f) => (
                  <li key={f.file_id} title={f.error}>
                    <span className="folder-path" title={f.path}>{f.path}</span>
                    <span className="folder-state">{f.error}</span>
                  </li>
                ))}
                {st.failed > failures.length && (
                  <li className="quiet-text">Showing {failures.length} of {formatCount(st.failed)}.</li>
                )}
              </ul>
            )}
            <FieldError message={failureError} />
          </>
        ) : (
          <p className="quiet-text">The search engine is not running, so nothing is known about progress.</p>
        )}
      </section>

      <p className="footnote">
        To start Spotcast at login, run <code>spotcast service install</code>.
      </p>
    </div>
  );
}
