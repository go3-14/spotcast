import { describe, expect, it } from "vitest";
import {
  formatBytes,
  formatDate,
  formatDimensions,
  gridColumns,
  hasLineNumbers,
  paneOpenByDefault,
  previewMaxPx,
  previewable,
  textLines,
} from "./preview";
import { GRID_COLUMNS, fileItem, moveIndex, type Item, type WireFile } from "./results";
import { cleanBlock } from "./format";

const file = (id: number, kind = "text"): WireFile => ({
  id,
  path: `/home/u/docs/f${id}.txt`,
  name: `f${id}.txt`,
  kind,
  reason: "name",
});

const photos = (n: number): Item[] => Array.from({ length: n }, (_, i) => fileItem(file(i + 1, "jpg"), "photo"));

describe("the size of a preview", () => {
  it("asks for 600 CSS pixels at this density, within the engine's limits", () => {
    expect(previewMaxPx(1)).toBe(600);
    expect(previewMaxPx(2)).toBe(1200);
    expect(previewMaxPx(3)).toBe(1600);
    expect(previewMaxPx(0.1)).toBe(64);
    expect(previewMaxPx(Number.NaN)).toBe(600);
  });
});

describe("the pane", () => {
  it("is open by default for a file or photo in the Files and Photos views only", () => {
    const text = fileItem(file(1), "file");
    const photo = fileItem(file(2, "jpg"), "photo");
    const app = { key: "app:x", kind: "app" } as Item;
    expect(paneOpenByDefault(text, "files")).toBe(true);
    expect(paneOpenByDefault(photo, "photos")).toBe(true);
    expect(paneOpenByDefault(text, "all")).toBe(false);
    expect(paneOpenByDefault(photo, "all")).toBe(false);
    expect(paneOpenByDefault(app, "all")).toBe(false);
    expect(paneOpenByDefault(null, "files")).toBe(false);
  });

  it("is only ever for files and photos", () => {
    expect(previewable(fileItem(file(1), "file"))).toBe(true);
    expect(previewable(null)).toBe(false);
    expect(previewable({ key: "app:x", kind: "app" } as Item)).toBe(false);
  });

  it("makes the photo grid three columns wide and leaves five without it", () => {
    expect(gridColumns(true)).toBe(3);
    expect(gridColumns(false)).toBe(GRID_COLUMNS);
  });
});

describe("keys follow the grid that is on screen", () => {
  it("moves a row down by the number of columns drawn", () => {
    const items = photos(12);
    expect(moveIndex(items, 0, "down", 8, 3)).toBe(3);
    expect(moveIndex(items, 0, "down", 8, 5)).toBe(5);
  });

  it("moves up and to the end of a short last row by the same count", () => {
    const items = photos(7);
    expect(moveIndex(items, 3, "up", 8, 3)).toBe(0);
    // With five columns index 3 is in the first row, so up stays where it is.
    expect(moveIndex(items, 3, "up", 8, 5)).toBe(3);
    // Seven photos in five columns: the last row holds index 5 and 6, so down from 2 lands on 6.
    expect(moveIndex(items, 2, "down", 8, 5)).toBe(6);
    expect(moveIndex(items, 2, "down", 8, 3)).toBe(5);
  });

  it("pages by two rows of whatever width is drawn", () => {
    const items = photos(30);
    expect(moveIndex(items, 0, "pageDown", 8, 3)).toBe(6);
    expect(moveIndex(items, 0, "pageDown", 8, 5)).toBe(10);
  });
});

describe("sizes and dates", () => {
  it("writes sizes in plain words", () => {
    expect(formatBytes(512)).toBe("512 bytes");
    expect(formatBytes(2_400_000)).toBe("2.4 MB");
    expect(formatBytes(3_000_000_000)).toBe("3 GB");
  });

  it("writes a date in plain words, and nothing for a date that is not known", () => {
    expect(formatDate(Date.UTC(2026, 11, 19, 12) / 1000)).toBe("19 Dec 2026");
    expect(formatDate(0)).toBe("");
    expect(formatDate(Number.NaN)).toBe("");
  });

  it("writes dimensions with a multiplication sign", () => {
    expect(formatDimensions(1200, 800)).toBe("1200 \u00d7 800 px");
  });
});

describe("text lines", () => {
  it("numbers the lines from the first one shown and keeps tabs", () => {
    expect(textLines("a\n\tb\n", 3)).toEqual([
      { number: 3, text: "a" },
      { number: 4, text: "\tb" },
    ]);
  });

  it("takes carriage returns as line ends and shows control characters as a replacement", () => {
    expect(textLines("a\r\nb\rc\u0007", 1).map((l) => l.text)).toEqual(["a", "b", "c\ufffd"]);
  });

  it("cleans the text the same way names are cleaned, but keeps layout", () => {
    expect(cleanBlock("x\ty\n\u202eevil")).toBe("x\ty\n\ufffdevil");
  });
});

describe("hasLineNumbers", () => {
  it("numbers plain text but not PDFs, documents and presentations", () => {
    expect(hasLineNumbers("text")).toBe(true);
    expect(hasLineNumbers("markdown")).toBe(true);
    expect(hasLineNumbers("code")).toBe(true);
    for (const kind of ["pdf", "document", "presentation"]) {
      expect(hasLineNumbers(kind)).toBe(false);
    }
  });
});
