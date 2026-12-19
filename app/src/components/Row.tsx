import { memo } from "react";
import { extensionMark, folderLabel, plainText, reasonLabel, shortenMiddle, type Part } from "../format";
import type { Item } from "../results";

interface Props {
  item: Item;
  id: string;
  selected: boolean;
  home: string | null;
  onSelect: (key: string) => void;
  onActivate: (key: string) => void;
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

function Mark({ item }: { item: Item }) {
  if (item.kind === "app") {
    const letter = Array.from(item.name.trim())[0]?.toUpperCase() ?? "?";
    return (
      <span className="mark mark-app" aria-hidden="true">
        {letter}
      </span>
    );
  }
  return (
    <span className="mark mark-file" aria-hidden="true">
      {extensionMark(item.name)}
    </span>
  );
}

/** A 44 px row for an app or a file. Memoized: an unchanged row is not drawn again. */
export const Row = memo(function Row({ item, id, selected, home, onSelect, onActivate }: Props) {
  const name = shortenMiddle(item.nameParts, 56);
  let second: React.ReactNode = null;
  let where = "";
  let secondText = "";
  let reason: string | null = null;
  if (item.kind === "app") {
    secondText = item.comment;
    second = item.comment;
  } else {
    reason = reasonLabel(item.reason);
    if (item.reason === "contents" && item.snippetParts.length > 0) {
      second = <Marked parts={item.snippetParts} />;
      secondText = plainText(item.snippetParts);
      if (item.line !== null) where = `line ${item.line}`;
      else if (item.page !== null) where = `page ${item.page}`;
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
      aria-label={[item.name, secondText, where].filter(Boolean).join(", ")}
      className="row"
      data-selected={selected || undefined}
      onMouseDown={(e) => e.preventDefault()}
      onClick={() => onSelect(item.key)}
      onDoubleClick={() => onActivate(item.key)}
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
