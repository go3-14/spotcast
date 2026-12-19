import { VIEWS, type View } from "../results";
import { LIST_ID } from "./Results";

const TITLES: Record<View, string> = { all: "All", apps: "Apps", files: "Files", photos: "Photos" };

interface Props {
  view: View;
  counts: Record<View, number>;
  onView: (view: View) => void;
}

/** Choose what the list shows. Keys: Ctrl+1 to Ctrl+4, Ctrl+Tab. The mouse works too. */
export function Tabs({ view, counts, onView }: Props) {
  return (
    <div className="tabs" role="tablist" aria-label="Show">
      {VIEWS.map((v, i) => (
        <button
          key={v}
          type="button"
          role="tab"
          tabIndex={-1}
          aria-selected={v === view}
          aria-controls={LIST_ID}
          aria-keyshortcuts={`Control+${i + 1}`}
          aria-label={`${TITLES[v]}, ${counts[v]}`}
          className="tab"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => onView(v)}
        >
          <span>{TITLES[v]}</span>
          <span className="count">{counts[v]}</span>
        </button>
      ))}
    </div>
  );
}
