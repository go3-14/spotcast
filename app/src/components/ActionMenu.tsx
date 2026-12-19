import type { ActionDef } from "../actions";

/** The id of the menu, and the ids of its items, for `aria-controls` and `aria-activedescendant`. */
export const ACTION_MENU_ID = "action-menu";
export function actionItemId(id: string): string {
  return `${ACTION_MENU_ID}-${id}`;
}

interface Props {
  items: readonly ActionDef[];
  active: number;
  onRun: (index: number) => void;
}

/** The actions for one item. The keys are handled by the page, the menu only shows them. */
export function ActionMenu({ items, active, onRun }: Props) {
  return (
    <div id={ACTION_MENU_ID} className="action-menu" role="menu" aria-label="Actions">
      {items.map((item, i) => (
        <div
          key={item.id}
          id={actionItemId(item.id)}
          role="menuitem"
          tabIndex={-1}
          aria-keyshortcuts={item.shortcut.replace("Ctrl+", "Control+")}
          className="action-item"
          data-active={i === active || undefined}
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => onRun(i)}
        >
          <span>{item.label}</span>
          <kbd>{item.shortcut}</kbd>
        </div>
      ))}
    </div>
  );
}
