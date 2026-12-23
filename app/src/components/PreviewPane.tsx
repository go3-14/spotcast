import { useEffect, useRef, useState } from "react";
import type { Backend } from "../backend";
import { folderLabel, pictureLabel, plainText, shortenMiddle } from "../format";
import type { Item } from "../results";
import { Marked } from "./Row";
import {
  PREVIEW_DELAY_MS,
  formatBytes,
  formatDate,
  formatDimensions,
  hasLineNumbers,
  previewMaxPx,
  previewable,
  textLines,
  type WirePreview,
} from "../preview";
import "../preview.css";

interface Props {
  backend: Backend;
  /** The selected row. Apps have no preview; nothing selected shows a sentence. */
  item: Item | null;
  home: string | null;
}

/** The answer to one request, with the key of the selection it was asked for. */
type Answer = { key: string; preview: WirePreview } | { key: string; error: string };

function messageOf(error: unknown): string {
  if (typeof error === "string" && error !== "") return error;
  if (error instanceof Error && error.message !== "") return error.message;
  return "The preview could not be shown.";
}

/**
 * The right-hand panel: what the selected file or photo looks like. The request is sent once
 * the selection has stayed put for a moment, and an answer is shown only for the selection it
 * was asked for, so a slow answer for an older row is never shown.
 */
export function PreviewPane({ backend, item, home }: Props) {
  const target = previewable(item) ? item : null;
  const id = target?.id;
  const path = target?.path;
  const line = target?.line ?? null;
  const page = target?.page ?? null;
  const key = target ? `${target.key}#${line ?? ""}#${page ?? ""}` : null;
  const [answer, setAnswer] = useState<Answer | null>(null);

  useEffect(() => {
    if (key === null || id === undefined || path === undefined) return;
    let cancelled = false;
    const timer = setTimeout(() => {
      backend
        .preview({ fileId: id, path, line, page, maxPx: previewMaxPx(window.devicePixelRatio) })
        .then(
          (preview) => {
            if (!cancelled) setAnswer({ key, preview });
          },
          (error: unknown) => {
            if (!cancelled) setAnswer({ key, error: messageOf(error) });
          },
        );
    }, PREVIEW_DELAY_MS);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [backend, key, id, path, line, page]);

  if (!target) {
    return (
      <section className="preview" aria-label="Preview">
        <p className="preview-quiet">Select a file or a photo to see it here.</p>
      </section>
    );
  }

  // A picture says how it was found, with the same words as its row. A picture found by its text
  // also shows the snippet, with its marked words. Other files show nothing new.
  const file = "fileKind" in target ? target : null;
  const picture = file !== null && file.fileKind === "image";
  const words = file !== null && picture ? pictureLabel(file.reason, file.also, true) : null;
  const byText = file !== null && (file.reason === "contents" || file.also.includes("contents"));
  const snippetOf = file !== null && picture && byText && file.snippetParts.length > 0;

  // Only an answer for the current selection is shown.
  const current = answer !== null && answer.key === key ? answer : null;
  const folder = plainText(shortenMiddle([{ text: folderLabel(target.path, home, 500), hit: false }], 48));
  return (
    <section className="preview" aria-label="Preview">
      <div className="preview-name">{target.name}</div>
      <div className="preview-folder" title={folderLabel(target.path, home, 500)}>
        {folder}
      </div>
      {words !== null && <p className="preview-found">{words}</p>}
      {snippetOf && file !== null && (
        <p className="preview-snippet">
          <Marked parts={file.snippetParts} />
        </p>
      )}
      {current === null && <p className="preview-quiet">Loading preview…</p>}
      {current !== null && "error" in current && <p className="preview-note" role="status">{current.error}</p>}
      {current !== null && "preview" in current && (
        <PreviewBody preview={current.preview} line={target.line} />
      )}
    </section>
  );
}

function PreviewBody({ preview, line }: { preview: WirePreview; line: number | null }) {
  const { content } = preview;
  const codeRef = useRef<HTMLDivElement>(null);
  const matchRef = useRef<HTMLDivElement>(null);
  const lines = content.type === "text" ? textLines(content.text, content.first_line) : [];
  // Documents have pages, not lines: their text has no line numbers and no matching line.
  const numbered = hasLineNumbers(preview.kind);

  // The matching line of a text search result is kept in view.
  useEffect(() => {
    const code = codeRef.current;
    const match = matchRef.current;
    if (code && match) code.scrollTop = Math.max(0, match.offsetTop - code.clientHeight / 2);
  }, [preview]);

  const shown = content.type !== "none";
  return (
    <>
      {!preview.exists && (
        <p className="preview-missing" role="status">
          This file is no longer on disk.
        </p>
      )}
      {!preview.exists && shown && <p className="preview-note">Last saved copy.</p>}
      {content.type === "image" && (
        <img
          className="preview-picture"
          src={`data:image/jpeg;base64,${content.jpeg}`}
          alt={`Preview of ${preview.name}`}
          width={content.width}
          height={content.height}
        />
      )}
      {content.type === "text" && (
        <div className="preview-code" ref={codeRef}>
          {lines.map((row) => {
            const matched = numbered && row.number === line;
            return (
              <div
                key={row.number}
                ref={matched ? matchRef : undefined}
                className={matched ? "preview-line preview-line-match" : "preview-line"}
              >
                {numbered && (
                  <span className="preview-line-no" aria-hidden="true">
                    {row.number}
                  </span>
                )}
                <span className="preview-line-text">{row.text}</span>
              </div>
            );
          })}
        </div>
      )}
      {content.type === "text" && content.truncated && (
        <p className="preview-truncated">Showing the first part.</p>
      )}
      {content.type === "none" && <p className="preview-quiet">{content.reason}</p>}
      <dl className="preview-meta">
        {content.type === "image" && (
          <>
            <dt>Dimensions</dt>
            <dd>{formatDimensions(content.width, content.height)}</dd>
          </>
        )}
        <dt>Size</dt>
        <dd>{formatBytes(preview.size)}</dd>
        {formatDate(preview.modified) !== "" && (
          <>
            <dt>Date</dt>
            <dd>{formatDate(preview.modified)}</dd>
          </>
        )}
      </dl>
    </>
  );
}
