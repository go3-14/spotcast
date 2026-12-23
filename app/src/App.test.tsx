import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import type { Backend, EngineState } from "./backend";
import type { WireFile, WireReply } from "./results";
import { makeSettings, makeStatus } from "./testing/fakeEngine";

function fakeBackend() {
  let results: ((reply: WireReply) => void) | undefined;
  let engine: ((state: EngineState) => void) | undefined;
  const searches: { query: string; generation: number }[] = [];
  const calls: string[] = [];
  let shown: (() => void) | undefined;
  const backend: Backend = {
    onShown: vi.fn(async (callback) => {
      calls.push("onShown");
      shown = callback;
      return () => {
        calls.push("unlisten");
      };
    }),
    hide: vi.fn(async () => {}),
    pageReady: vi.fn(async () => {
      calls.push("pageReady");
    }),
    painted: vi.fn(async () => {}),
    search: vi.fn(async (query: string, generation: number) => {
      searches.push({ query, generation });
    }),
    onResults: vi.fn(async (callback) => {
      results = callback;
      return () => {};
    }),
    onEngineState: vi.fn(async (callback) => {
      engine = callback;
      return () => {};
    }),
    engineState: vi.fn(async () => ({ connected: true })),
    home: vi.fn(async () => "/home/u"),
    request: vi.fn(async (body: { type: string }) =>
      body.type === "settings" ? { type: "settings", settings: makeSettings() } : { type: "status", ...makeStatus({}) },
    ),
    resultsPainted: vi.fn(async () => {}),
    act: vi.fn(async () => {}),
    preview: vi.fn(() => new Promise<never>(() => {})),
  };
  return {
    backend,
    calls,
    searches,
    show: () => shown?.(),
    reply: (reply: WireReply) => act(() => results?.(reply)),
    engineState: (state: EngineState) => act(() => engine?.(state)),
  };
}

afterEach(cleanup);

describe("App", () => {
  it("has a labelled search input with a placeholder", async () => {
    const { backend } = fakeBackend();
    await act(async () => {
      render(<App backend={backend} />);
    });
    const input = screen.getByLabelText("Search files, photos and apps");
    expect(input).toHaveProperty("placeholder", "Search files, photos and apps");
  });

  it("tells the program it is ready only after it listens for the show event", async () => {
    const { backend, calls } = fakeBackend();
    await act(async () => {
      render(<App backend={backend} />);
    });
    expect(calls).toEqual(["onShown", "pageReady"]);
  });

  it("hides on Escape", async () => {
    const { backend } = fakeBackend();
    await act(async () => {
      render(<App backend={backend} />);
    });
    await userEvent.keyboard("{Escape}");
    expect(backend.hide).toHaveBeenCalledTimes(1);
  });

  it("focuses the input and selects its text when shown", async () => {
    const { backend, show } = fakeBackend();
    await act(async () => {
      render(<App backend={backend} />);
    });
    const input = screen.getByRole("combobox") as HTMLInputElement;
    await userEvent.type(input, "report");
    input.blur();
    expect(document.activeElement).not.toBe(input);
    act(() => show());
    expect(document.activeElement).toBe(input);
    expect(input.selectionStart).toBe(0);
    expect(input.selectionEnd).toBe("report".length);
  });

  it("reports a painted frame after two animation frames", async () => {
    // Let frames asked for by an earlier test pass, so they do not land in this one.
    await new Promise((resolve) => setTimeout(resolve, 100));
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => frames.push(cb));
    try {
      const { backend, show } = fakeBackend();
      await act(async () => {
        render(<App backend={backend} />);
      });
      act(() => show());
      expect(backend.painted).not.toHaveBeenCalled();
      frames.shift()?.(0);
      expect(backend.painted).not.toHaveBeenCalled();
      frames.shift()?.(0);
      expect(backend.painted).toHaveBeenCalledTimes(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("stops listening when it goes away", async () => {
    const { backend, calls } = fakeBackend();
    let view!: ReturnType<typeof render>;
    await act(async () => {
      view = render(<App backend={backend} />);
    });
    view.unmount();
    expect(calls).toContain("unlisten");
  });
});

const wire = (id: number, name = `file${id}.txt`, extra: Partial<WireFile> = {}): WireFile => ({
  id,
  path: `/home/u/docs/${name}`,
  name,
  kind: "text",
  reason: "name",
  name_parts: [{ text: name }],
  ...extra,
});

async function open(onActivate = vi.fn(), onSelect = vi.fn()) {
  const f = fakeBackend();
  await act(async () => {
    render(<App backend={f.backend} onActivate={onActivate} onSelect={onSelect} />);
  });
  return { ...f, onActivate, onSelect };
}

describe("results", () => {
  it("searches on every key without waiting, with rising generations", async () => {
    const { searches } = await open();
    const start = searches.length;
    await userEvent.type(screen.getByRole("combobox"), "abc");
    const typed = searches.slice(start);
    expect(typed.map((s) => s.query)).toEqual(["a", "ab", "abc"]);
    expect(typed[2]!.generation).toBeGreaterThan(typed[0]!.generation);
  });

  it("is a combobox over a listbox with groups and options", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "f");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({ generation: g, complete: true, apps: [{ id: "x.desktop", name: "Xed", comment: "Edit", name_parts: [{ text: "Xed" }] }], items: [wire(1), wire(2)], photos: [wire(3, "p.jpg", { reason: "looks_like" })] });
    const input = screen.getByRole("combobox");
    expect(input.getAttribute("aria-expanded")).toBe("true");
    const list = screen.getByRole("listbox");
    expect(input.getAttribute("aria-controls")).toBe(list.id);
    expect(list.getAttribute("aria-live")).toBeNull();
    expect(screen.getAllByRole("group").map((x) => x.getAttribute("aria-label"))).toEqual(["Apps", "Files", "Photos"]);
    const options = screen.getAllByRole("option");
    expect(options.length).toBe(4);
    expect(options[0]!.getAttribute("aria-selected")).toBe("true");
    expect(input.getAttribute("aria-activedescendant")).toBe(options[0]!.id);
    expect(screen.getByLabelText("p.jpg")).toBeTruthy();
    expect(screen.getAllByText("~/docs").length).toBe(2);
  });

  it("moves with the arrows and activates with Enter, and the selection survives later replies", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "f");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({ generation: g, complete: false, items: [wire(1), wire(2)] });
    await userEvent.keyboard("{ArrowDown}");
    expect(screen.getAllByRole("option")[1]!.getAttribute("aria-selected")).toBe("true");
    await f.reply({ generation: g, complete: true, items: [wire(9), wire(1), wire(2)] });
    const options = screen.getAllByRole("option");
    expect(options.map((o) => o.getAttribute("aria-selected"))).toEqual(["false", "true", "false"]);
    await userEvent.keyboard("{Enter}");
    expect(f.onActivate).toHaveBeenCalledTimes(1);
    expect(f.onActivate.mock.calls[0]![0].key).toBe("file:2");
    expect(f.onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ key: "file:2" }));
  });

  it("ignores replies of an older query", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "ab");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({ generation: g - 1, complete: true, items: [wire(1)] });
    expect(screen.queryAllByRole("option").length).toBe(0);
    await f.reply({ generation: g, complete: true, items: [wire(2)] });
    expect(screen.getAllByRole("option").length).toBe(1);
  });

  it("does not select on hover, selects on click and activates on double click", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "f");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({ generation: g, complete: true, items: [wire(1), wire(2)] });
    const second = screen.getAllByRole("option")[1]!;
    await userEvent.hover(second);
    expect(second.getAttribute("aria-selected")).toBe("false");
    await userEvent.click(second);
    expect(second.getAttribute("aria-selected")).toBe("true");
    expect(f.onActivate).not.toHaveBeenCalled();
    await userEvent.dblClick(second);
    expect(f.onActivate).toHaveBeenCalledTimes(1);
  });

  it("switches views with Ctrl+number and Ctrl+Tab", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "f");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({ generation: g, complete: true, apps: [{ id: "a", name: "A", name_parts: [{ text: "A" }] }], items: [wire(1)] });
    await userEvent.keyboard("{Control>}2{/Control}");
    expect(screen.getAllByRole("option").length).toBe(1);
    expect(screen.getByRole("tab", { selected: true }).textContent).toContain("Apps");
    await userEvent.keyboard("{Control>}{Tab}{/Control}");
    expect(screen.getByRole("tab", { selected: true }).textContent).toContain("Files");
    await userEvent.keyboard("{Control>}{Shift>}{Tab}{/Shift}{/Control}");
    expect(screen.getByRole("tab", { selected: true }).textContent).toContain("Apps");
  });

  it("does not say nothing was found when only another view is empty", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "zz");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({ generation: g, complete: true, items: [wire(1)] });
    await userEvent.keyboard("{Control>}4{/Control}");
    expect(screen.queryByText(/Nothing found/)).toBeNull();
    expect(screen.getByText(/Nothing of this kind/)).toBeTruthy();
  });

  it("says the engine is starting while it does not answer yet, and recovers", async () => {
    const f = await open();
    await f.engineState({ connected: false, starting: true, message: "x" });
    expect(screen.getByText(/The search engine is starting/)).toBeTruthy();
    expect(screen.queryByText(/not running/)).toBeNull();
    await f.engineState({ connected: true, starting: false });
    expect(screen.queryByText(/The search engine is/)).toBeNull();
  });

  it("names the start command the engine sends, such as the AppImage file", async () => {
    const f = await open();
    await f.engineState({ connected: false, message: "x", command: "Spotcast-0.1.0-x86_64.AppImage engine" });
    expect(screen.getByText("Spotcast-0.1.0-x86_64.AppImage engine").tagName).toBe("CODE");
    expect(screen.queryByText("spotcastd")).toBeNull();
    await f.engineState({ connected: true });
  });

  it("says the engine is not running, and recovers", async () => {
    const f = await open();
    await f.engineState({ connected: false, message: "x" });
    expect(screen.getByText(/The search engine is not running/)).toBeTruthy();
    expect(screen.getByText("spotcastd").tagName).toBe("CODE");
    await f.engineState({ connected: true });
    expect(screen.queryByText(/The search engine is not running/)).toBeNull();
  });

  it("says nothing was found only when the search is complete", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "zz");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({ generation: g, complete: false });
    expect(screen.queryByText(/Nothing found/)).toBeNull();
    await f.reply({ generation: g, complete: true });
    expect(screen.getByText("Nothing found for \u201czz\u201d.")).toBeTruthy();
  });

  it("renders names and snippets as text, with bidi controls replaced", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "x");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({
      generation: g,
      complete: true,
      items: [wire(1, "<b>evil</b>\u202egnp.txt", { reason: "contents", snippet_parts: [{ text: "see " }, { text: "<img src=x>", hit: true }], line: 3 })],
    });
    expect(document.querySelector("img")).toBeNull();
    const row = screen.getByRole("option");
    expect(row.textContent).toContain("<b>evil</b>\ufffdgnp.txt");
    expect(row.textContent).toContain("line 3");
    expect(row.textContent).toContain("Contents");
    expect(row.querySelector("b.hit")?.textContent).toBe("<img src=x>");
  });

  it("labels a hit by meaning and shows its line without highlights", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "x");
    const g = f.searches[f.searches.length - 1]!.generation;
    await f.reply({
      generation: g,
      complete: true,
      items: [wire(1, "bread.txt", { reason: "meaning", snippet_parts: [{ text: "feed the levain" }], line: 3 })],
    });
    const row = screen.getByRole("option");
    expect(row.textContent).toContain("feed the levain");
    expect(row.textContent).toContain("line 3");
    expect(row.textContent).toContain("Similar meaning");
    expect(row.querySelector("b.hit")).toBeNull();
  });

  it("does not search or act while composing", async () => {
    const f = await open();
    const input = screen.getByRole("combobox") as HTMLInputElement;
    const before = f.searches.length;
    input.focus();
    fireEvent.compositionStart(input);
    fireEvent.change(input, { target: { value: "k" } });
    fireEvent.keyDown(window, { key: "Escape", isComposing: true });
    expect(f.backend.hide).not.toHaveBeenCalled();
    expect(f.searches.length).toBe(before);
    fireEvent.compositionEnd(input, { data: "k" });
    expect(f.searches.length).toBe(before + 1);
  });

  it("announces the count once, after the search is complete and quiet", async () => {
    vi.useFakeTimers();
    try {
      const f = fakeBackend();
      await act(async () => {
        render(<App backend={f.backend} />);
      });
      const g = f.searches[f.searches.length - 1]!.generation;
      await f.reply({ generation: g, complete: false, items: [wire(1)] });
      act(() => void vi.advanceTimersByTime(600));
      expect(screen.getByRole("status").textContent).toBe("");
      await f.reply({ generation: g, complete: true, items: [wire(1), wire(2)] });
      act(() => void vi.advanceTimersByTime(400));
      expect(screen.getByRole("status").textContent).toBe("");
      act(() => void vi.advanceTimersByTime(200));
      expect(screen.getByRole("status").textContent).toBe("2 results");
    } finally {
      vi.useRealTimers();
    }
  });

  it("clears the old list after 80 ms, shows the photo wait after 300 ms, and holds Enter", async () => {
    vi.useFakeTimers();
    try {
      const onActivate = vi.fn();
      const f = fakeBackend();
      await act(async () => {
        render(<App backend={f.backend} onActivate={onActivate} />);
      });
      let g = f.searches[f.searches.length - 1]!.generation;
      await f.reply({ generation: g, complete: true, items: [wire(1)] });
      const input = screen.getByRole("combobox") as HTMLInputElement;
      act(() => {
        fireEvent.change(input, { target: { value: "n" } });
      });
      g = f.searches[f.searches.length - 1]!.generation;
      expect(screen.getAllByRole("option").length).toBe(1);
      fireEvent.keyDown(window, { key: "Enter" });
      expect(onActivate).not.toHaveBeenCalled();
      act(() => void vi.advanceTimersByTime(90));
      expect(screen.queryAllByRole("option").length).toBe(0);
      act(() => void vi.advanceTimersByTime(250));
      await f.reply({ generation: g, complete: false, items: [wire(5)] });
      expect(onActivate).toHaveBeenCalledTimes(1);
      expect(onActivate.mock.calls[0]![0].key).toBe("file:5");
    } finally {
      vi.useRealTimers();
    }
  });

  it("says photos are being looked at only after 300 ms without the final reply", async () => {
    vi.useFakeTimers();
    try {
      const f = fakeBackend();
      await act(async () => {
        render(<App backend={f.backend} />);
      });
      const g = f.searches[f.searches.length - 1]!.generation;
      await f.reply({ generation: g, complete: false, items: [wire(5)] });
      expect(screen.queryByText("Looking through photos\u2026")).toBeNull();
      act(() => void vi.advanceTimersByTime(310));
      expect(screen.getByText("Looking through photos\u2026")).toBeTruthy();
      await f.reply({ generation: g, complete: true, items: [wire(5)] });
      expect(screen.queryByText("Looking through photos\u2026")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("searches the same text again when it is shown", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "abc");
    const before = f.searches.length;
    act(() => f.show());
    expect(f.searches.length).toBe(before + 1);
    expect(f.searches[before]!.query).toBe("abc");
  });
});

describe("the preview pane", () => {
  const paneShown = () => screen.queryByRole("region", { name: "Preview" }) !== null;

  it("is off in the All view at first, and Ctrl+I shows and hides it", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "r");
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, items: [wire(1)] });
    expect(paneShown()).toBe(false);
    await userEvent.keyboard("{Control>}i{/Control}");
    expect(paneShown()).toBe(true);
    await userEvent.keyboard("{Control>}i{/Control}");
    expect(paneShown()).toBe(false);
  });

  it("opens for a file in the Files view, and stays as Ctrl+I left it", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "r");
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, items: [wire(1)] });
    await userEvent.keyboard("{Control>}3{/Control}");
    expect(paneShown()).toBe(true);
    await userEvent.keyboard("{Control>}i{/Control}");
    expect(paneShown()).toBe(false);
    await userEvent.keyboard("{Control>}1{/Control}");
    await userEvent.keyboard("{Control>}3{/Control}");
    expect(paneShown()).toBe(false);
  });

  it("is not shown for an app", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "x");
    await f.reply({
      generation: f.searches[f.searches.length - 1]!.generation,
      complete: true,
      apps: [{ id: "x.desktop", name: "Xed", name_parts: [{ text: "Xed" }] }],
    });
    await userEvent.keyboard("{Control>}i{/Control}");
    expect(paneShown()).toBe(true);
    expect(screen.getByText("Select a file or a photo to see it here.")).toBeTruthy();
    expect(f.backend.preview).not.toHaveBeenCalled();
  });

  it("moves through the photo grid by the columns on screen: three with the pane, five without", async () => {
    const f = await open();
    await userEvent.type(screen.getByRole("combobox"), "p");
    const photos = Array.from({ length: 7 }, (_, i) => wire(i + 1, `p${i + 1}.jpg`, { reason: "looks_like" }));
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, photos });
    await userEvent.keyboard("{Control>}4{/Control}");
    // Photos view with a photo selected: the pane is open and the grid has three columns.
    expect(paneShown()).toBe(true);
    const grid = document.querySelector(".grid") as HTMLElement;
    expect(grid.style.gridTemplateColumns).toContain("repeat(3");
    const selectedName = () => screen.getAllByRole("option").find((o) => o.getAttribute("aria-selected") === "true")?.getAttribute("aria-label");
    expect(selectedName()).toBe("p1.jpg");
    await userEvent.keyboard("{ArrowDown}");
    expect(selectedName()).toBe("p4.jpg");

    // Closed: five columns. From p4 (first row) Up stays, and Down reaches the short last
    // row at p7, which is where the five-column layout puts it.
    await userEvent.keyboard("{Control>}i{/Control}");
    expect(document.querySelector(".grid")!.getAttribute("style")).toContain("repeat(5");
    await userEvent.keyboard("{ArrowUp}");
    expect(selectedName()).toBe("p4.jpg");
    await userEvent.keyboard("{ArrowDown}");
    expect(selectedName()).toBe("p7.jpg");
  });
});
