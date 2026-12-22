import { act as react, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { makeSettings, makeStatus } from "./testing/fakeEngine";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { actionsFor, appIconUrl, commandFor, errorText, footerHints } from "./actions";
import { fileItem } from "./results";
import type { Backend, EngineState } from "./backend";
import type { WireApp, WireFile, WireReply } from "./results";

function fakeBackend(actResult: () => Promise<void> = async () => {}) {
  let results: ((reply: WireReply) => void) | undefined;
  let shown: (() => void) | undefined;
  const searches: { query: string; generation: number }[] = [];
  const backend: Backend = {
    onShown: vi.fn(async (callback) => {
      shown = callback;
      return () => {};
    }),
    hide: vi.fn(async () => {}),
    pageReady: vi.fn(async () => {}),
    painted: vi.fn(async () => {}),
    search: vi.fn(async (query: string, generation: number) => {
      searches.push({ query, generation });
    }),
    onResults: vi.fn(async (callback) => {
      results = callback;
      return () => {};
    }),
    onEngineState: vi.fn(async () => () => {}),
    engineState: vi.fn(async (): Promise<EngineState> => ({ connected: true })),
    home: vi.fn(async () => "/home/u"),
    request: vi.fn(async (body: { type: string }) =>
      body.type === "settings"
        ? { type: "settings", settings: makeSettings() }
        : { type: "status", ...makeStatus({}) },
    ),
    resultsPainted: vi.fn(async () => {}),
    act: vi.fn(actResult),
    preview: vi.fn(() => new Promise<never>(() => {})),
  };
  return {
    backend,
    searches,
    reply: (reply: WireReply) => react(() => results?.(reply)),
    /** The launcher is shown again: the page's show callback runs. */
    show: () => react(() => shown?.()),
  };
}

function wire(id: number, name: string): WireFile {
  return {
    id,
    path: `/home/u/Docs/${name}`,
    name,
    kind: "file",
    reason: "name",
    name_parts: [{ text: name }],
  };
}

function wireApp(id: string, name: string): WireApp {
  return { id, name, comment: "A tool", name_parts: [{ text: name }] };
}

/** Renders the page and types `query`, then answers with `items` and `apps`. */
async function withResults(query: string, items: WireFile[], apps: WireApp[] = []) {
  const f = fakeBackend();
  await react(async () => {
    render(<App backend={f.backend} />);
  });
  await userEvent.type(screen.getByRole("combobox"), query);
  const generation = f.searches[f.searches.length - 1]!.generation;
  await f.reply({ generation, complete: true, items, apps });
  return f;
}

const input = () => screen.getByRole("combobox") as HTMLInputElement;
const rows = () => screen.getAllByRole("option");

afterEach(cleanup);

describe("opening, showing and copying", () => {
  it("Enter opens the selected file with the path from the search", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledTimes(1);
    expect(f.backend.act).toHaveBeenCalledWith("open_file", { fileId: 1, path: "/home/u/Docs/a.txt", page: null, line: null });
  });

  it("Enter launches the selected app by its id only", async () => {
    const f = await withResults("t", [], [wireApp("tool.desktop", "Tool")]);
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledWith("launch_app", { id: "tool.desktop" });
  });

  it("a double click opens the row", async () => {
    const f = await withResults("a", [wire(1, "a.txt"), wire(2, "b.txt")]);
    await userEvent.dblClick(rows()[1]!);
    expect(f.backend.act).toHaveBeenCalledWith("open_file", { fileId: 2, path: "/home/u/Docs/b.txt", page: null, line: null });
  });

  it("Ctrl+Enter shows the file in its folder", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}{Enter}{/Control}");
    expect(f.backend.act).toHaveBeenCalledWith("reveal_file", { fileId: 1, path: "/home/u/Docs/a.txt" });
    expect(f.backend.hide).not.toHaveBeenCalled();
  });

  it("Ctrl+Shift+C copies the path, says so, and stays open", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}{Shift>}C{/Shift}{/Control}");
    expect(f.backend.act).toHaveBeenCalledWith("copy_path", { fileId: 1, path: "/home/u/Docs/a.txt" });
    expect(screen.getByText("Path copied")).toBeTruthy();
    expect(f.backend.hide).not.toHaveBeenCalled();
  });

  it("plain Ctrl+C is left to the input", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    const notPrevented = fireEvent.keyDown(input(), { key: "c", ctrlKey: true });
    expect(notPrevented).toBe(true);
    expect(f.backend.act).not.toHaveBeenCalled();
  });

  it("does nothing for an app's path, copy or folder", async () => {
    const f = await withResults("t", [], [wireApp("tool.desktop", "Tool")]);
    await userEvent.keyboard("{Control>}{Shift>}C{/Shift}{/Control}");
    await userEvent.keyboard("{Control>}{Enter}{/Control}");
    expect(f.backend.act).not.toHaveBeenCalled();
  });
});

describe("the action menu", () => {
  it("lists a file's actions with their shortcuts", async () => {
    await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    const menu = screen.getByRole("menu");
    const items = within(menu).getAllByRole("menuitem");
    expect(items.map((i) => i.textContent)).toEqual([
      "OpenEnter",
      "Show in folderCtrl+Enter",
      "Copy pathCtrl+Shift+C",
    ]);
  });

  it("lists only Open for an app", async () => {
    await withResults("t", [], [wireApp("tool.desktop", "Tool")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    expect(within(screen.getByRole("menu")).getAllByRole("menuitem").map((i) => i.textContent)).toEqual([
      "OpenEnter",
    ]);
  });

  it("does not open without a selection", async () => {
    await withResults("zzz", []);
    await userEvent.keyboard("{Control>}k{/Control}");
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("Down and Enter run the item that is active in the menu", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    expect(input().getAttribute("aria-activedescendant")).toBe("action-menu-open");
    await userEvent.keyboard("{ArrowDown}");
    expect(input().getAttribute("aria-activedescendant")).toBe("action-menu-reveal");
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledTimes(1);
    expect(f.backend.act).toHaveBeenCalledWith("reveal_file", { fileId: 1, path: "/home/u/Docs/a.txt" });
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("Escape closes only the menu, keeps the launcher and returns to the input", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    await userEvent.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(f.backend.hide).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(input());
  });

  it("typing closes the menu and the typed text reaches the input", async () => {
    await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    await userEvent.keyboard("x");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(input().value).toBe("ax");
  });

  it("a press on another row closes the menu, so Enter acts on the new selection", async () => {
    const f = await withResults("a", [wire(1, "a.txt"), wire(2, "b.txt")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    await userEvent.click(rows()[1]!);
    expect(screen.queryByRole("menu")).toBeNull();
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledTimes(1);
    expect(f.backend.act).toHaveBeenCalledWith("open_file", { fileId: 2, path: "/home/u/Docs/b.txt", page: null, line: null });
  });

  it("a right click on another row closes the menu and opens one for that row", async () => {
    const f = await withResults("a", [wire(1, "a.txt"), wire(2, "b.txt")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    fireEvent.mouseDown(rows()[1]!, { button: 2 });
    expect(screen.queryByRole("menu")).toBeNull();
    fireEvent.contextMenu(rows()[1]!);
    expect(screen.getByRole("menu")).toBeTruthy();
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledTimes(1);
    expect(f.backend.act).toHaveBeenCalledWith("open_file", { fileId: 2, path: "/home/u/Docs/b.txt", page: null, line: null });
  });

  it("changing the view closes the menu", async () => {
    await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    await userEvent.keyboard("{Control>}2{/Control}");
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("showing the launcher again closes the menu, so Enter cannot run it", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}k{/Control}");
    await userEvent.keyboard("{ArrowDown}{ArrowDown}");
    await f.show();
    expect(screen.queryByRole("menu")).toBeNull();
    // Shown again, the page searches once more; the results come back before Enter can act.
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, items: [wire(1, "a.txt")] });
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledTimes(1);
    expect(vi.mocked(f.backend.act).mock.calls[0]![0]).toBe("open_file");
  });

  it("showing the launcher again clears Path copied", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Control>}{Shift>}C{/Shift}{/Control}");
    expect(screen.getByText("Path copied")).toBeTruthy();
    await f.show();
    expect(screen.queryByText("Path copied")).toBeNull();
  });

  it("an error survives the show that its own failure caused, but not a later show", async () => {
    const holder: { show: () => void } = { show: () => {} };
    const f = fakeBackend(async () => {
      holder.show();
      throw "This file is no longer on disk.";
    });
    holder.show = () => void f.show();
    await react(async () => {
      render(<App backend={f.backend} />);
    });
    await userEvent.type(input(), "a");
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, items: [wire(1, "a.txt")] });
    await userEvent.keyboard("{Enter}");
    expect((await screen.findByRole("alert")).textContent).toBe("This file is no longer on disk.");
    await f.show();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("a repeated Enter, Ctrl+Enter, Ctrl+Shift+C or Ctrl+K does nothing", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    const field = input();
    fireEvent.keyDown(field, { key: "Enter", repeat: true });
    fireEvent.keyDown(field, { key: "Enter", ctrlKey: true, repeat: true });
    fireEvent.keyDown(field, { key: "C", ctrlKey: true, shiftKey: true, repeat: true });
    fireEvent.keyDown(field, { key: "k", ctrlKey: true, repeat: true });
    expect(f.backend.act).not.toHaveBeenCalled();
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("a second Enter while the same action is in flight does not start it again", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    f.backend.act = vi.fn(() => new Promise<void>(() => {}));
    await userEvent.keyboard("{Enter}");
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledTimes(1);
  });

  it("an action in flight does not block the same key on another item", async () => {
    const f = await withResults("a", [wire(1, "a.txt"), wire(2, "b.txt")]);
    f.backend.act = vi.fn(() => new Promise<void>(() => {}));
    await userEvent.keyboard("{Enter}");
    await userEvent.keyboard("{ArrowDown}{Enter}");
    expect(f.backend.act).toHaveBeenCalledTimes(2);
  });

  it("showing the launcher again frees an action that is still waiting", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    f.backend.act = vi.fn(() => new Promise<void>(() => {}));
    await userEvent.keyboard("{Enter}");
    await f.show();
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, items: [wire(1, "a.txt")] });
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledTimes(2);
  });

  it("a right click while the query is pending opens no menu", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.type(input(), "b");
    expect(rows().length).toBeGreaterThan(0);
    fireEvent.contextMenu(rows()[0]!);
    expect(screen.queryByRole("menu")).toBeNull();
    expect(f.backend.act).not.toHaveBeenCalled();
  });

  it("a right click selects the row and opens its menu for it", async () => {
    const f = await withResults("a", [wire(1, "a.txt"), wire(2, "b.txt")]);
    fireEvent.contextMenu(rows()[1]!);
    expect(rows()[1]!.getAttribute("aria-selected")).toBe("true");
    expect(screen.getByRole("menu")).toBeTruthy();
    await userEvent.keyboard("{Enter}");
    expect(f.backend.act).toHaveBeenCalledWith("open_file", { fileId: 2, path: "/home/u/Docs/b.txt", page: null, line: null });
  });
});

describe("errors and messages", () => {
  it("shows a failed action in the alert line until the next key press", async () => {
    const f = fakeBackend(async () => {
      throw "This file is no longer on disk.";
    });
    await react(async () => {
      render(<App backend={f.backend} />);
    });
    await userEvent.type(input(), "a");
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, items: [wire(1, "a.txt"), wire(2, "b.txt")] });
    await userEvent.keyboard("{Enter}");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("This file is no longer on disk.");
    await userEvent.keyboard("{ArrowDown}");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("a click on another row clears the message too", async () => {
    const f = fakeBackend(async () => {
      throw "No.";
    });
    await react(async () => {
      render(<App backend={f.backend} />);
    });
    await userEvent.type(input(), "a");
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, items: [wire(1, "a.txt"), wire(2, "b.txt")] });
    await userEvent.keyboard("{Enter}");
    await screen.findByRole("alert");
    await userEvent.click(rows()[1]!);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("a successful action shows no message and does not hide the launcher from the page", async () => {
    const f = await withResults("a", [wire(1, "a.txt")]);
    await userEvent.keyboard("{Enter}");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(f.backend.hide).not.toHaveBeenCalled();
  });

  it("a failed copy stays in the alert line and the footer keeps its keys", async () => {
    const f = fakeBackend(async () => {
      throw "The clipboard did not answer in time.";
    });
    await react(async () => {
      render(<App backend={f.backend} />);
    });
    await userEvent.type(input(), "a");
    await f.reply({ generation: f.searches[f.searches.length - 1]!.generation, complete: true, items: [wire(1, "a.txt")] });
    await userEvent.keyboard("{Control>}{Shift>}C{/Shift}{/Control}");
    expect((await screen.findByRole("alert")).textContent).toContain("clipboard");
    expect(screen.queryByText("Path copied")).toBeNull();
  });
});

describe("footer", () => {
  it("shows the main keys for a file, an app and nothing", async () => {
    await withResults("a", [wire(1, "a.txt")]);
    expect(screen.getByText("Enter open · Ctrl+Enter show in folder · Ctrl+K actions · Esc close")).toBeTruthy();
    cleanup();
    await withResults("t", [], [wireApp("tool.desktop", "Tool")]);
    expect(screen.getByText("Enter open · Ctrl+K actions · Esc close")).toBeTruthy();
    cleanup();
    await withResults("zzz", []);
    expect(screen.getByText("Esc close")).toBeTruthy();
  });
});

describe("app icons", () => {
  it("shows the letter until the icon has loaded, and keeps it when there is none", async () => {
    await withResults("t", [], [wireApp("tool.desktop", "Tool")]);
    const row = rows()[0]!;
    const img = row.querySelector("img");
    expect(img?.getAttribute("src")).toBe(appIconUrl("tool.desktop"));
    expect(img?.hidden).toBe(true);
    expect(row.querySelector(".mark")?.textContent).toBe("T");
    fireEvent.error(img!);
    expect(rows()[0]!.querySelector("img")).toBeNull();
    expect(rows()[0]!.querySelector(".mark")?.textContent).toBe("T");
  });
});

describe("the pure parts", () => {
  it("say which menu and command an item has", () => {
    const file = { kind: "file" as const, id: 3, path: "/x/-a b.txt" } as Parameters<typeof actionsFor>[0];
    expect(actionsFor(file).map((a) => a.id)).toEqual(["open", "reveal", "copy"]);
    expect(commandFor(file, "copy")).toEqual({ command: "copy_path", args: { fileId: 3, path: "/x/-a b.txt" } });
    const app = { kind: "app" as const, id: "a.desktop" } as Parameters<typeof actionsFor>[0];
    expect(commandFor(app, "reveal")).toBeNull();
    expect(footerHints(null)).toBe("Esc close");
  });

  it("sends the page of a document and the line of text to open, and nothing extra for photos", () => {
    const pdf = { ...fileItem(wire(4, "paper.pdf"), "file"), page: 3, line: null };
    expect(commandFor(pdf, "open")).toEqual({
      command: "open_file",
      args: { fileId: 4, path: "/home/u/Docs/paper.pdf", page: 3, line: null },
    });
    const text = { ...fileItem(wire(5, "notes.md"), "file"), page: null, line: 12 };
    expect(commandFor(text, "open")).toEqual({
      command: "open_file",
      args: { fileId: 5, path: "/home/u/Docs/notes.md", page: null, line: 12 },
    });
    const photo = { ...fileItem(wire(6, "p.jpg"), "photo"), page: 2, line: 2 };
    expect(commandFor(photo, "open")).toEqual({
      command: "open_file",
      args: { fileId: 6, path: "/home/u/Docs/p.jpg" },
    });
    // Reveal and copy never carry a position.
    expect(commandFor(pdf, "reveal")).toEqual({
      command: "reveal_file",
      args: { fileId: 4, path: "/home/u/Docs/paper.pdf" },
    });
  });

  it("turns any error into a sentence", () => {
    expect(errorText("No.")).toBe("No.");
    expect(errorText(new Error("Bad"))).toBe("Bad");
    expect(errorText({})).toBe("The action did not work.");
    expect(errorText("   ")).toBe("The action did not work.");
  });
});

describe("the enabled argument", () => {
  it("with enabled false no key acts and no menu opens", async () => {
    const { renderHook } = await import("@testing-library/react");
    const { useItemActions } = await import("./useItemActions");
    const f = fakeBackend();
    const file = fileItem(wire(1, "a.txt"), "file");
    const { result } = renderHook(() =>
      useItemActions({
        backend: f.backend,
        selected: file,
        findItem: () => file,
        inputRef: { current: null },
        view: "all",
        enabled: false,
      }),
    );
    fireEvent.keyDown(window, { key: "Enter" });
    fireEvent.keyDown(window, { key: "Enter", ctrlKey: true });
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    result.current.run(file, "open");
    result.current.openMenu(file);
    expect(f.backend.act).not.toHaveBeenCalled();
    expect(result.current.menu).toBeNull();
  });
});
