import type { Settings, StatusInfo } from "../engine";
import { statusText } from "../status";

interface Props {
  /** The main keys for the selected item, or what Escape does here. */
  hints: string;
  /** A short message that takes the place of the keys, such as "Path copied". */
  notice?: string | null;
  status: StatusInfo | null;
  settings: Settings | null;
  settingsOpen: boolean;
  onSettings: () => void;
}

/**
 * One line: the keys (or a message) on the left, the engine's status and the Settings button
 * on the right. The keys shrink first, with an ellipsis, so the button is never pushed out.
 */
export function Footer({ hints, notice, status, settings, settingsOpen, onSettings }: Props) {
  const text = status ? statusText(status, settings) : "";
  return (
    <footer className="footer">
      <span className="footer-text" aria-live="polite">
        {notice ?? hints}
      </span>
      <span className="footer-right">
        {text !== "" && <span className="footer-status">{text}</span>}
        <button
          type="button"
          className="footer-button"
          aria-keyshortcuts="Control+,"
          aria-expanded={settingsOpen}
          onClick={onSettings}
        >
          Settings
        </button>
      </span>
    </footer>
  );
}
