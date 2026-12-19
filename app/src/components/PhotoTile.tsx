import { memo } from "react";
import { shortenMiddle, plainText } from "../format";
import type { FileItem } from "../results";

interface Props {
  item: FileItem;
  id: string;
  selected: boolean;
  onSelect: (key: string) => void;
  onActivate: (key: string) => void;
  onMenu: (key: string) => void;
}

/** One photo in the grid. Until thumbnails exist, the name on a plain square. */
export const PhotoTile = memo(function PhotoTile({ item, id, selected, onSelect, onActivate, onMenu }: Props) {
  const label = plainText(shortenMiddle(item.nameParts, 36));
  return (
    <div
      id={id}
      role="option"
      aria-selected={selected}
      aria-label={item.name}
      className="tile"
      data-selected={selected || undefined}
      onMouseDown={(e) => e.preventDefault()}
      onClick={() => onSelect(item.key)}
      onDoubleClick={() => onActivate(item.key)}
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu(item.key);
      }}
    >
      <span className="tile-name">{label}</span>
    </div>
  );
});
