import type { Settings, StatusInfo } from "../engine";
import { statusText } from "../status";

interface Props {
  status: StatusInfo | null;
  settings: Settings | null;
  settingsOpen: boolean;
  onSettings: () => void;
}

export function Footer({ status, settings, settingsOpen, onSettings }: Props) {
  const text = status ? statusText(status, settings) : "";
  return (
    <footer className="footer">
      <span>
        <kbd>Esc</kbd> closes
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
