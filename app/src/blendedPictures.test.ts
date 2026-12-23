import { describe, expect, it } from "vitest";
import { type Action, type State, type WireFile, counts, initialState, reduce, selectedItem, visibleItems } from "./results";
import { pictureLabel, reasonLabel } from "./format";

// A picture found by its text, and by its look too (`also`), as the engine sends it.
const blended = (id: number): WireFile =>
  ({
    id,
    path: `/d/b${id}.png`,
    name: `b${id}.png`,
    kind: "image",
    reason: "contents",
    also: ["looks_like"],
    score: 0.5,
    name_parts: [{ text: `b${id}.png` }],
    snippet_parts: [{ text: "gate" }],
  }) as WireFile;
const text = (id: number): WireFile =>
  ({
    id,
    path: `/d/t${id}.txt`,
    name: `t${id}.txt`,
    kind: "text",
    reason: "contents",
    name_parts: [{ text: `t${id}.txt` }],
    snippet_parts: [{ text: "hi" }],
  }) as WireFile;
const look = (id: number): WireFile =>
  ({
    id,
    path: `/d/l${id}.jpg`,
    name: `l${id}.jpg`,
    kind: "image",
    reason: "looks_like",
    score: 0.3,
    name_parts: [{ text: `l${id}.jpg` }],
  }) as WireFile;

const query: Action = { type: "query", query: "gate", generation: 1 };
const reply = (complete: boolean, items: WireFile[], photos: WireFile[] = []): Action => ({
  type: "reply",
  reply: { generation: 1, complete, items, photos },
});
const run = (actions: Action[]): State => actions.reduce(reduce, initialState);
const keys = (s: State) => visibleItems(s).map((i) => i.key);
const view = (name: "all" | "files" | "photos"): Action => ({ type: "view", view: name });

describe("a picture found both ways", () => {
  it("is one row in All and in Files, and the Photos tab has it once", () => {
    const s = run([query, reply(true, [text(1), blended(2)])]);
    expect(keys(s)).toEqual(["file:1", "photo:2"]);
    expect(run([query, reply(true, [text(1), blended(2)]), view("photos")]).sections.photos.map((i) => i.key)).toEqual([
      "photo:2",
    ]);
    expect(counts(s.sections)).toEqual({ all: 2, apps: 0, files: 2, photos: 1 });
  });

  it("is a photo under All when it only looks like the query", () => {
    const s = run([query, reply(true, [text(1)], [look(9)])]);
    expect(keys(s)).toEqual(["file:1", "photo:9"]);
    expect(counts(s.sections)).toEqual({ all: 2, apps: 0, files: 1, photos: 1 });
  });

  it("comes first in the Photos grid, then the other photos", () => {
    const s = run([query, reply(true, [text(1), blended(2)], [look(9)])]);
    expect(run([query, reply(true, [text(1), blended(2)], [look(9)]), view("photos")]).sections.photos.map((i) => i.key)).toEqual(
      ["photo:2", "photo:9"],
    );
    expect(counts(s.sections)).toEqual({ all: 3, apps: 0, files: 2, photos: 2 });
  });

  it("moves up on the last reply, and the selection stays on the same picture", () => {
    let s = run([query, reply(false, [text(1), text(3), blended(2)])]);
    s = reduce(s, { type: "select", key: "photo:2" });
    s = reduce(s, reply(true, [blended(2), text(1), text(3)]));
    expect(keys(s)).toEqual(["photo:2", "file:1", "file:3"]);
    expect(selectedItem(s)?.key).toBe("photo:2");
    // The same picture is selected in the Photos grid, and back in All.
    s = reduce(s, view("photos"));
    expect(selectedItem(s)?.key).toBe("photo:2");
    s = reduce(s, view("all"));
    expect(selectedItem(s)?.key).toBe("photo:2");
  });

  it("does not move the rows of a reply that has no picture found both ways", () => {
    let s = run([query, reply(false, [text(1), text(3)])]);
    s = reduce(s, reply(true, [text(3), text(1)]));
    expect(keys(s)).toEqual(["file:1", "file:3"]);
  });
});

describe("labels for a picture", () => {
  it("says it was found by its text, and by its look", () => {
    expect(pictureLabel("contents", [], true)).toBe("Text in picture");
    expect(pictureLabel("contents", ["looks_like"], true)).toBe("Text in picture, looks like it");
    expect(pictureLabel("name", ["contents", "looks_like"], true)).toBe("Text in picture, looks like it");
  });

  it("says nothing for a photo that is only a look, or for a file", () => {
    expect(pictureLabel("looks_like", [], true)).toBeNull();
    expect(pictureLabel("contents", [], false)).toBeNull();
    expect(reasonLabel("contents")).toBe("Contents");
  });
});

describe("a picture below the cut of the files", () => {
  it("is in the photo grid of All, once, and counted once", () => {
    const files = [1, 2, 3, 4, 5, 6, 7].map((id) => text(id));
    const s = run([query, reply(true, [...files, blended(9)])]);
    const shown = keys(s);
    expect(shown).toEqual(["file:1", "file:2", "file:3", "file:4", "file:5", "file:6", "photo:9"]);
    expect(shown.filter((k) => k === "photo:9")).toHaveLength(1);
    expect(counts(s.sections)).toEqual({ all: 8, apps: 0, files: 8, photos: 1 });
  });
});

describe("the label of each reason, with and without the look", () => {
  const cases: [string, string[], string | null][] = [
    ["contents", [], "Text in picture"],
    ["contents", ["looks_like"], "Text in picture, looks like it"],
    ["meaning", [], "Similar meaning"],
    ["meaning", ["looks_like"], "Similar meaning, looks like it"],
    // Found by its text as well: "Similar meaning" is left out, `also` keeps it.
    ["meaning", ["contents"], "Text in picture"],
    ["meaning", ["contents", "looks_like"], "Text in picture, looks like it"],
    ["path", [], "Path"],
    ["path", ["looks_like"], "Path, looks like it"],
    ["similar_name", [], "Similar name"],
    ["similar_name", ["looks_like"], "Similar name, looks like it"],
    ["spelling", [], "Spelling"],
    ["spelling", ["looks_like"], "Spelling, looks like it"],
    ["name", [], null],
    ["name", ["looks_like"], "Looks like it"],
    ["looks_like", [], null],
  ];
  it.each(cases)("reason %s with also %j", (reason, also, expected) => {
    expect(pictureLabel(reason, also, true)).toBe(expected);
  });
});

describe("the selection on a picture that the last reply moves into the files", () => {
  it("stays on it, and the arrow keys go on from its new place", () => {
    let s = run([query, reply(false, [text(1), text(3)], [look(9)])]);
    s = reduce(s, { type: "select", key: "photo:9" });
    s = reduce(s, reply(true, [text(1), blended(9), text(3)]));
    expect(keys(s)).toEqual(["file:1", "photo:9", "file:3"]);
    expect(selectedItem(s)?.key).toBe("photo:9");
    s = reduce(s, { type: "move", motion: "down", page: 5, columns: 5 });
    expect(selectedItem(s)?.key).toBe("file:3");
    s = reduce(s, { type: "move", motion: "up", page: 5, columns: 5 });
    s = reduce(s, { type: "move", motion: "up", page: 5, columns: 5 });
    expect(selectedItem(s)?.key).toBe("file:1");
  });
});

describe("the selection while replies arrive", () => {
  it("is the first row after the last reply, when the user has not moved it", () => {
    let s = run([query, reply(false, [text(1), text(3)])]);
    s = reduce(s, reply(true, [blended(9), text(1), text(3)]));
    expect(keys(s)[0]).toBe("photo:9");
    expect(selectedItem(s)?.key).toBe("photo:9");
  });

  it("stays on the row the user chose, when a later reply moves it", () => {
    let s = run([query, reply(false, [text(1), text(3)])]);
    s = reduce(s, { type: "select", key: "file:3" });
    s = reduce(s, reply(true, [blended(9), text(1), text(3)]));
    expect(selectedItem(s)?.key).toBe("file:3");
  });

  it("is kept when the user has moved with the arrow keys, not only clicked", () => {
    let s = run([query, reply(false, [text(1), text(3)])]);
    s = reduce(s, { type: "move", motion: "down", page: 5, columns: 5 });
    s = reduce(s, reply(true, [blended(9), text(1), text(3)]));
    expect(selectedItem(s)?.key).toBe("file:3");
  });

  it("Enter after the last reply opens the first row, or the row the user chose", () => {
    let s = run([query, reply(false, [text(1), text(3)])]);
    s = reduce(s, reply(true, [blended(9), text(1), text(3)]));
    s = reduce(s, { type: "enter" });
    expect(s.toActivate?.key).toBe("photo:9");

    let t = run([query, reply(false, [text(1), text(3)])]);
    t = reduce(t, { type: "select", key: "file:3" });
    t = reduce(t, reply(true, [blended(9), text(1), text(3)]));
    t = reduce(t, { type: "enter" });
    expect(t.toActivate?.key).toBe("file:3");
  });

  it("is cleared by a new query, so the first row is selected again", () => {
    let s = run([query, reply(false, [text(1), text(3)])]);
    s = reduce(s, { type: "select", key: "file:3" });
    s = reduce(s, { type: "query", query: "next", generation: 2 });
    s = reduce(s, { type: "reply", reply: { generation: 2, complete: true, items: [text(1), text(3)] } });
    expect(selectedItem(s)?.key).toBe("file:1");
  });
});

describe("the Photos grid is in visual order", () => {
  it("puts the highest score first over the results that look like the query and the photos", () => {
    const high = { ...look(8), score: 0.7 } as WireFile;
    const s = run([query, reply(true, [blended(2)], [look(9), high])]);
    expect(s.sections.photos.map((i) => i.key)).toEqual(["photo:8", "photo:2", "photo:9"]);
  });
});
