import { memo, useEffect, useMemo, useRef, useState, type RefObject } from "react";
import { shortenMiddle, plainText, pictureLabel } from "../format";
import type { FileItem } from "../results";
import { thumbnailUrl } from "../backend";
import "../preview.css";

interface Props {
  item: FileItem;
  id: string;
  selected: boolean;
  onSelect: (key: string) => void;
  onActivate: (key: string) => void;
  onMenu: (key: string) => void;
}

/** A tile starts loading its picture this far before it comes into the list's view. */
export const NEAR_MARGIN = "200px 0px";

/**
 * True once the element has been near the visible part of its scrolling list. It stays true:
 * a tile that was seen is not unloaded, so scrolling back is not a wait. Without an
 * IntersectionObserver (old engines, tests) it is true at once.
 */
export function useNear(ref: RefObject<Element | null>): boolean {
  const [near, setNear] = useState(false);
  useEffect(() => {
    if (near) return;
    const el = ref.current;
    if (!el) return;
    if (typeof IntersectionObserver === "undefined") {
      setNear(true);
      return;
    }
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          observer.disconnect();
          setNear(true);
        }
      },
      { rootMargin: NEAR_MARGIN },
    );
    observer.observe(el);
    return () => observer.disconnect();
  }, [near, ref]);
  return near;
}

type Picture = "loading" | "shown" | "missing";

/**
 * One photo in the grid: a picture of a fixed shape, with the name below on one line. The
 * picture is asked of the program only when the tile is near the view. With no picture the
 * name stands in the picture's place, as before thumbnails existed.
 */
export const PhotoTile = memo(function PhotoTile({ item, id, selected, onSelect, onActivate, onMenu }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const near = useNear(ref);
  const [picture, setPicture] = useState<Picture>("loading");
  const label = plainText(shortenMiddle(item.nameParts, 36));
  const url = useMemo(() => thumbnailUrl(item.id, item.path), [item.id, item.path]);
  return (
    <div
      id={id}
      role="option"
      aria-selected={selected}
      aria-label={[item.name, pictureLabel(item.reason, item.also, true)].filter(Boolean).join(", ")}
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
      <div className="tile-picture" ref={ref}>
        {near && picture !== "missing" && (
          <img
            src={url}
            alt=""
            loading="lazy"
            decoding="async"
            onLoad={() => setPicture("shown")}
            onError={() => setPicture("missing")}
          />
        )}
        {picture === "missing" && <span className="tile-placeholder">{label}</span>}
      </div>
      <span className="tile-name">{picture === "missing" ? "" : label}</span>
    </div>
  );
});
