import { memo, useState } from "react";
import { appIconUrl } from "../actions";
import {
  extensionMark,
  folderLabel,
  pictureLabel,
  plainText,
  reasonLabel,
  shortenMiddle,
  type Part,
} from "../format";
import { type AppItem, type Item, placeLabel } from "../results";

interface Props {
  item: Item;
  id: string;
  selected: boolean;
  home: string | null;
  onSelect: (key: string) => void;
  onActivate: (key: string) => void;
  onMenu: (key: string) => void;
}

/** The matched parts in bold and in the accent colour: not colour only. Always text. */
export function Marked({ parts }: { parts: readonly Part[] }) {
  return (
    <>
      {parts.map((part, i) =>
        part.hit ? (
          <b className="hit" key={i}>
            {part.text}
          </b>
        ) : (
          <span key={i}>{part.text}</span>
        ),
      )}
    </>
  );
}

/** An app's icon from the program. Until it has loaded, or when there is none, the letter. */
function AppMark({ item }: { item: AppItem }) {
  const [icon, setIcon] = useState<"loading" | "shown" | "none">("loading");
  const letter = Array.from(item.name.trim())[0]?.toUpperCase() ?? "?";
  return (
    <span className="mark mark-app" aria-hidden="true">
      {icon !== "none" && (
        <img
          className="icon"
          src={appIconUrl(item.id)}
          alt=""
          hidden={icon !== "shown"}
          onLoad={() => setIcon("shown")}
          onError={() => setIcon("none")}
        />
      )}
      {icon !== "shown" && letter}
    </span>
  );
}

function Mark({ item }: { item: Item }) {
  if (item.kind === "app") return <AppMark item={item} />;
  return (
    <span className="mark mark-file" aria-hidden="true">
      {extensionMark(item.name)}
    </span>
  );
}

/** A 44 px row for an app or a file. Memoized: an unchanged row is not drawn again. */
export const Row = memo(function Row({ item, id, selected, home, onSelect, onActivate, onMenu }: Props) {
  const name = shortenMiddle(item.nameParts, 56);
  let second: React.ReactNode = null;
  let where = "";
  let secondText = "";
  let reason: string | null = null;
  if (item.kind === "app") {
    secondText = item.comment;
    second = item.comment;
  } else {
    reason = pictureLabel(item.reason, item.also, item.fileKind === "image") ?? reasonLabel(item.reason);
    if ((item.reason === "contents" || item.reason === "meaning") && item.snippetParts.length > 0) {
      second = <Marked parts={item.snippetParts} />;
      secondText = plainText(item.snippetParts);
      if (item.line !== null) where = `line ${item.line}`;
      else where = placeLabel(item.fileKind, item.page, item.heading);
    } else {
      secondText = folderLabel(item.path, home);
      second = secondText;
    }
  }
  return (
    <div
      id={id}
      role="option"
      aria-selected={selected}
      aria-label={[item.name, secondText, where, reason].filter(Boolean).join(", ")}
      className="row"
      data-selected={selected || undefined}
      onMouseDown={(e) => e.preventDefault()}
      onClick={() => onSelect(item.key)}
      onDoubleClick={() => onActivate(item.key)}
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu(item.key);
      }}
    >
      <Mark item={item} />
      <span className="texts">
        <span className="name">
          <Marked parts={name} />
        </span>
        <span className="second">
          <span className="second-text">{second}</span>
          {where && <span className="where">{where}</span>}
        </span>
      </span>
      {reason && <span className="reason">{reason}</span>}
    </div>
  );
});
