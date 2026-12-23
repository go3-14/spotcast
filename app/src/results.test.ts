import { describe, expect, it } from "vitest";
import {
  type Action,
  type Motion,
  type State,
  type WireFile,
  type WireReply,
  initialState,
  placeLabel,
  mergeSection,
  moveIndex,
  reduce,
  selectedItem,
  visibleItems,
  fileItem,
  type FileItem,
} from "./results";

const file = (id: number, name = `f${id}.txt`, extra: Partial<WireFile> = {}): WireFile => ({
  id,
  path: `/d/${name}`,
  name,
  kind: "text",
  reason: "name",
  name_parts: [{ text: name }],
  ...extra,
});
const app = (id: string) => ({ id, name: id, name_parts: [{ text: id }] });
const reply = (generation: number, complete: boolean, parts: { apps?: string[]; files?: number[]; photos?: number[] }): Action => ({
  type: "reply",
  reply: {
    generation,
    complete,
    apps: (parts.apps ?? []).map(app),
    items: (parts.files ?? []).map((i) => file(i)),
    photos: (parts.photos ?? []).map((i) => file(i, `p${i}.jpg`, { reason: "looks_like" })),
  },
});
const run = (actions: Action[], from: State = initialState) => actions.reduce(reduce, from);
const keys = (s: State) => visibleItems(s).map((i) => i.key);
const q = (query: string, generation: number): Action => ({ type: "query", query, generation });

describe("the first reply of a query", () => {
  it("selects the first row, apps before files before photos", () => {
    const s = run([q("a", 1), reply(1, false, { apps: ["x"], files: [1], photos: [2] })]);
    expect(s.selectedKey).toBe("app:x");
    expect(s.pending).toBe(false);
    expect(keys(s)).toEqual(["app:x", "file:1", "photo:2"]);
  });
  it("tells the same file as a name hit and as a photo apart", () => {
    const s = run([q("a", 1), reply(1, true, { files: [5], photos: [5] })]);
    expect(keys(s)).toEqual(["file:5", "photo:5"]);
  });
  it("with nothing selects nothing, and a later reply selects the first row", () => {
    let s = run([q("a", 1), reply(1, false, {})]);
    expect(s.selectedKey).toBeNull();
    s = run([reply(1, true, { files: [3, 4] })], s);
    expect(s.selectedKey).toBe("file:3");
  });
});

describe("later replies of the same query", () => {
  it("never change the selection and never move rows", () => {
    let s = run([q("a", 1), reply(1, false, { files: [1, 2, 3] }), { type: "select", key: "file:2" }]);
    s = reduce(s, reply(1, false, { files: [9, 3, 1, 2, 8], photos: [7] }));
    expect(s.selectedKey).toBe("file:2");
    expect(keys(s)).toEqual(["file:1", "file:2", "file:3", "file:9", "file:8", "photo:7"]);
  });
  it("keeps the same file selected when the engine reorders the list", () => {
    let s = run([q("a", 1), reply(1, false, { files: [1, 2, 3] }), { type: "select", key: "file:3" }]);
    // The fused list: a hit found by meaning now comes first, and the order changed.
    s = reduce(s, {
      type: "reply",
      reply: {
        generation: 1,
        complete: true,
        items: [file(9, "m.txt", { reason: "meaning" }), file(3, "f3.txt", { reason: "contents" }), file(2), file(1)],
      },
    });
    expect(s.selectedKey).toBe("file:3");
    const selected = selectedItem(s);
    expect(selected?.kind !== "app" && selected?.id).toBe(3);
  });
  it("keeps a row the reply lost only if it is selected", () => {
    let s = run([q("a", 1), reply(1, false, { files: [1, 2, 3] }), { type: "select", key: "file:2" }]);
    s = reduce(s, reply(1, true, { files: [3] }));
    expect(keys(s)).toEqual(["file:2", "file:3"]);
    expect(s.selectedKey).toBe("file:2");
  });
  it("replaces the content of a row in place", () => {
    let s = run([q("a", 1), reply(1, false, { files: [1, 2] })]);
    const before = s.sections.files[1];
    s = reduce(s, {
      type: "reply",
      reply: { generation: 1, complete: true, items: [file(1), file(2, "f2.txt", { reason: "contents", snippet_parts: [{ text: "hi", hit: true }], line: 4 })] },
    });
    const after = s.sections.files[1] as FileItem;
    expect(after).not.toBe(before);
    expect(after.snippetParts).toEqual([{ text: "hi", hit: true }]);
    expect(after.line).toBe(4);
  });
  it("keeps the identity of rows that did not change, so they are not drawn again", () => {
    let s = run([q("a", 1), reply(1, false, { files: [1, 2] })]);
    const first = s.sections.files[0];
    s = reduce(s, reply(1, true, { files: [1, 2, 3] }));
    expect(s.sections.files[0]).toBe(first);
  });
  it("complete follows the reply", () => {
    const s = run([q("a", 1), reply(1, false, {}), reply(1, true, {})]);
    expect(s.complete).toBe(true);
  });
});

describe("older queries", () => {
  it("replies of an older generation change nothing", () => {
    const s = run([q("a", 1), q("ab", 2)]);
    expect(reduce(s, reply(1, true, { files: [1] }))).toBe(s);
  });
  it("an older query action is ignored", () => {
    const s = run([q("a", 1), q("ab", 2)]);
    expect(reduce(s, q("a", 1))).toBe(s);
  });
  it("the old rows may stay until the first reply or expiry, and cannot be selected or moved", () => {
    let s = run([q("a", 1), reply(1, true, { files: [1, 2] })]);
    s = reduce(s, q("ab", 2));
    expect(keys(s)).toEqual(["file:1", "file:2"]);
    expect(reduce(s, { type: "select", key: "file:2" })).toBe(s);
    expect(reduce(s, { type: "move", motion: "down", page: 8, columns: 5 })).toBe(s);
    s = reduce(s, { type: "expire", generation: 2 });
    expect(keys(s)).toEqual([]);
    expect(s.selectedKey).toBeNull();
  });
  it("the first reply of the new query replaces everything", () => {
    let s = run([q("a", 1), reply(1, true, { files: [1, 2] }), q("ab", 2)]);
    s = reduce(s, reply(2, false, { files: [7] }));
    expect(keys(s)).toEqual(["file:7"]);
    expect(s.selectedKey).toBe("file:7");
  });
  it("an old expiry timer does not clear the newer query's rows", () => {
    let s = run([q("a", 1), q("ab", 2), reply(2, false, { files: [1] })]);
    s = reduce(s, { type: "expire", generation: 2 });
    expect(keys(s)).toEqual(["file:1"]);
    expect(reduce(s, { type: "expire", generation: 1 })).toBe(s);
  });
});

describe("Enter", () => {
  it("activates the selected row", () => {
    const s = run([q("a", 1), reply(1, true, { files: [1, 2] }), { type: "move", motion: "down", page: 8, columns: 5 }, { type: "enter" }]);
    expect(s.toActivate?.key).toBe("file:2");
    expect(reduce(s, { type: "activated" }).toActivate).toBeNull();
  });
  it("pressed while the list is old is remembered and used once on the first reply", () => {
    let s = run([q("a", 1), reply(1, true, { files: [1] }), q("ab", 2), { type: "enter" }]);
    expect(s.toActivate).toBeNull();
    expect(s.enterPending).toBe(true);
    s = reduce(s, reply(2, false, { files: [5, 6] }));
    expect(s.toActivate?.key).toBe("file:5");
    s = reduce(s, { type: "activated" });
    s = reduce(s, reply(2, true, { files: [5, 6] }));
    expect(s.toActivate).toBeNull();
  });
  it("is forgotten on a further keystroke, on hide and on an empty reply", () => {
    const base = run([q("a", 1), q("ab", 2), { type: "enter" }]);
    expect(reduce(base, q("abc", 3)).enterPending).toBe(false);
    expect(reduce(base, { type: "hide" }).enterPending).toBe(false);
    const empty = reduce(base, reply(2, false, {}));
    expect(empty.toActivate).toBeNull();
    expect(empty.enterPending).toBe(false);
    expect(reduce(empty, reply(2, true, { files: [1] })).toActivate).toBeNull();
  });
});

describe("views", () => {
  const many = run([
    q("a", 1),
    reply(1, true, { apps: ["a", "b", "c", "d", "e", "f"], files: [1, 2, 3, 4, 5, 6, 7, 8], photos: [1, 2] }),
  ]);
  it("All is cut to 4 apps and 6 files, then every photo", () => {
    expect(visibleItems(many).length).toBe(4 + 6 + 2);
  });
  it("the other views show everything of one kind", () => {
    expect(visibleItems(reduce(many, { type: "view", view: "apps" })).length).toBe(6);
    expect(visibleItems(reduce(many, { type: "view", view: "files" })).length).toBe(8);
    expect(visibleItems(reduce(many, { type: "view", view: "photos" })).length).toBe(2);
  });
  it("switching keeps the selection if it is still there, else takes the first row", () => {
    const onFile = reduce(many, { type: "select", key: "file:2" });
    expect(reduce(onFile, { type: "view", view: "files" }).selectedKey).toBe("file:2");
    expect(reduce(onFile, { type: "view", view: "photos" }).selectedKey).toBe("photo:1");
  });
});

describe("moving", () => {
  const sample = run([q("a", 1), reply(1, true, { apps: ["x"], files: [1, 2], photos: [1, 2, 3, 4, 5, 6, 7] })]);
  const items = visibleItems(sample);
  const m = (from: number, motion: Motion, page = 8, columns = 5) => moveIndex(items, from, motion, page, columns);
  it("goes up and down through lists without wrapping", () => {
    expect(m(0, "up")).toBe(0);
    expect(m(0, "down")).toBe(1);
    expect(m(2, "down")).toBe(3); // from the last file into the first tile
    expect(m(10, "down")).toBe(10);
  });
  it("moves in two dimensions in the photo grid", () => {
    expect(m(3, "right")).toBe(4);
    expect(m(3, "left")).toBe(3);
    expect(m(3, "down")).toBe(8);
    expect(m(4, "down")).toBe(9);
    expect(m(8, "up")).toBe(3);
    expect(m(5, "down")).toBe(9);
    expect(m(3, "up")).toBe(2);
    expect(m(9, "down")).toBe(9);
  });
  it("goes to the end of a shorter last row when moving down from above it", () => {
    expect(m(7, "down")).toBe(9);
  });
  it("jumps by pages and to the ends", () => {
    expect(m(0, "pageDown")).toBe(8);
    expect(m(9, "pageUp")).toBe(0);
    expect(m(1, "pageUp")).toBe(0);
    expect(m(4, "home")).toBe(0);
    expect(m(4, "end")).toBe(9);
  });
  it("starts from the first row when nothing is selected", () => {
    expect(m(-1, "down")).toBe(0);
    expect(m(-1, "end")).toBe(9);
    expect(moveIndex([], -1, "down", 8, 5)).toBe(-1);
  });
});

describe("sanitizing", () => {
  it("shows bidi overrides in names as a replacement character", () => {
    const item = fileItem(file(1, "evil\u202egnp.exe"), "file");
    expect(item.name).toBe("evil\ufffdgnp.exe");
    expect(item.nameParts.map((p) => p.text).join("")).toBe("evil\ufffdgnp.exe");
  });
});

describe("mergeSection", () => {
  it("is stable with no change", () => {
    const rows = [1, 2, 3].map((i) => fileItem(file(i), "file"));
    const again = [1, 2, 3].map((i) => fileItem(file(i), "file"));
    const out = mergeSection(rows, again, null);
    expect(out).toEqual(rows);
    out.forEach((row, i) => expect(row).toBe(rows[i]));
  });
});

// A small seeded random number generator, so a failure can be repeated.
function lcg(seed: number) {
  let x = seed >>> 0;
  return () => {
    x = (Math.imul(x, 1664525) + 1013904223) >>> 0;
    return x / 2 ** 32;
  };
}

describe("random sequences of replies keep both rules", () => {
  for (let seed = 1; seed <= 200; seed++) {
    it(`seed ${seed}`, () => {
      const rnd = lcg(seed);
      const pick = (n: number) => Math.floor(rnd() * n);
      let s = initialState;
      let generation = 0;
      // The keys of every reply of each generation.
      const allowed = new Map<number, Set<string>>();
      const sentOf = (g: number) => allowed.get(g) ?? allowed.set(g, new Set()).get(g)!;
      for (let step = 0; step < 60; step++) {
        const before = s;
        const roll = rnd();
        let action: Action;
        if (roll < 0.15) {
          generation++;
          action = q("q" + generation, generation);
        } else if (roll < 0.75 && generation > 0) {
          // Often a reply of an older generation, which must be dropped.
          const g = rnd() < 0.3 ? Math.max(1, generation - 1 - pick(3)) : generation;
          const wire: WireReply = {
            generation: g,
            complete: rnd() < 0.3,
            apps: Array.from({ length: pick(6) }, () => app(`a${pick(8)}`)),
            items: Array.from({ length: pick(10) }, () => file(pick(15), undefined, rnd() < 0.3 ? { reason: "contents", snippet_parts: [{ text: "s" + pick(3) }] } : {})),
            photos: Array.from({ length: pick(8) }, () => file(pick(10), "p.jpg")),
          };
          action = { type: "reply", reply: wire };
          if (g === generation) {
            const set = sentOf(g);
            for (const a of wire.apps ?? []) set.add(`app:${a.id}`);
            for (const f of wire.items ?? []) set.add(`file:${f.id}`);
            for (const f of wire.photos ?? []) set.add(`photo:${f.id}`);
          }
        } else if (roll < 0.8) action = { type: "expire", generation: pick(2) ? generation : generation - 1 };
        else if (roll < 0.85) action = { type: "slow", generation };
        else if (roll < 0.9) action = { type: "view", view: (["all", "apps", "files", "photos"] as const)[pick(4)]! };
        else if (roll < 0.95) action = { type: "move", motion: (["up", "down", "left", "right", "pageDown", "pageUp", "home", "end"] as const)[pick(8)]!, page: 8, columns: 5 };
        else action = { type: "enter" };
        s = reduce(before, action);

        if (action.type === "reply" && action.reply.generation !== before.generation) {
          expect(s).toBe(before); // rule 2: an older reply changes nothing
        }
        if (!s.pending) {
          // Rule 2: only rows of replies of this query are shown.
          const set = sentOf(s.generation);
          for (const item of [...s.sections.apps, ...s.sections.files, ...s.sections.photos]) {
            expect(set.has(item.key)).toBe(true);
          }
        }
        // Rule 1: a reply of the same query keeps the rows in their order, except that the last reply
        // may move the Photos grid into visual order. The selection stays on the user's row; until
        // the user has moved it, it is the first row.
        if (action.type === "reply" && !before.pending && action.reply.generation === before.generation) {
          const finalReply = action.reply.complete;
          const names = finalReply ? (["apps", "files"] as const) : (["apps", "files", "photos"] as const);
          for (const name of names) {
            const stay = before.sections[name].map((i) => i.key).filter((k) => s.sections[name].some((i) => i.key === k));
            expect(s.sections[name].map((i) => i.key).slice(0, stay.length)).toEqual(stay);
          }
          if (before.touched && before.selectedKey !== null && s.sections.photos.concat(s.sections.files).some((i) => i.key === before.selectedKey)) {
            expect(s.selectedKey).toBe(before.selectedKey);
          }
        }
        // After a reply, until the user has moved or clicked, the first row is selected.
        if (action.type === "reply" && action.reply.generation === before.generation && !s.pending && !s.touched && s.selectedKey !== null) {
          expect(s.selectedKey).toBe(visibleItems(s)[0]?.key ?? null);
        }
        // The selection is always a row that is shown (never stale or invisible).
        if (s.selectedKey !== null && !s.pending) {
          expect(selectedItem(s)).not.toBeNull();
        }
        // Nothing is ever activated from a list of an older query.
        if (s.pending) expect(s.toActivate).toBeNull();
        // No duplicate keys in what is shown.
        const all = [...s.sections.apps, ...s.sections.files, ...s.sections.photos].map((i) => i.key);
        expect(new Set(all).size).toBe(all.length);
      }
    });
  }
});

describe("where a hit is in a document", () => {
  it("says slide for a presentation and page for other documents", () => {
    expect(placeLabel("presentation", 3, null)).toBe("slide 3");
    expect(placeLabel("document", 2, null)).toBe("page 2");
    expect(placeLabel("pdf", 1, null)).toBe("page 1");
  });

  it("adds the heading after the page, and shows a heading alone", () => {
    expect(placeLabel("presentation", 3, "Results")).toBe("slide 3 · Results");
    expect(placeLabel("document", null, "Intro")).toBe("Intro");
    expect(placeLabel("document", null, null)).toBe("");
  });

  it("shortens a long heading to 60 characters, on one line", () => {
    const short = placeLabel("document", null, `  a   long\n heading ${"x".repeat(80)}`);
    expect(Array.from(short).length).toBe(60);
    expect(short.endsWith("…")).toBe(true);
    expect(short.startsWith("a long heading xx")).toBe(true);
  });

  it("reads the heading of a file, and an older engine sends none", () => {
    const file = fileItem({ id: 1, path: "/d/a.pptx", name: "a.pptx", kind: "presentation", reason: "contents", page: 2, heading: "  Plan " }, "file");
    expect(file.heading).toBe("Plan");
    const old = fileItem({ id: 2, path: "/d/b.pdf", name: "b.pdf", kind: "pdf", reason: "contents", page: 4 }, "file");
    expect(old.heading).toBeNull();
  });
});
