import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { fakeEngine, HOME } from "./testing/fakeEngine";
import type { WireFile, WireReply } from "./results";

afterEach(cleanup);

const folders = [{ id: 1, path: `${HOME}/Documents`, state: "ready", added_at: 0 }];

// The keys that act on the selected result. Each is typed as the user would type it.
const RESULT_KEYS: [string, string][] = [
  ["Enter", "{Enter}"],
  ["Ctrl+Enter", "{Control>}{Enter}{/Control}"],
  ["Ctrl+K", "{Control>}k{/Control}"],
  ["Ctrl+Shift+C", "{Control>}{Shift>}c{/Shift}{/Control}"],
  ["Ctrl+I", "{Control>}i{/Control}"],
];

const OPEN_SETTINGS = "{Control>},{/Control}";

function wireFile(id: number, name: string): WireFile {
  return { id, path: `${HOME}/Documents/${name}`, name, kind: "file", reason: "name", name_parts: [{ text: name }] };
}

/** Renders the page, shows it, and answers the search with one file. */
async function mount(engine: ReturnType<typeof fakeEngine>, onActivate = vi.fn()) {
  await act(async () => {
    render(<App backend={engine.backend} onActivate={onActivate} />);
  });
  act(() => engine.show());
  return onActivate;
}

function answerWithFile(engine: ReturnType<typeof fakeEngine>, name = "notes.txt") {
  const generation = engine.searches.at(-1)?.generation ?? 1;
  const reply: WireReply = { generation, complete: true, apps: [], items: [wireFile(7, name)], photos: [] };
  act(() => engine.reply(reply));
}

describe("result keys with settings open", () => {
  it.each(RESULT_KEYS)("%s acts on nothing, opens no menu and draws no preview", async (_label, keys) => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    const onActivate = await mount(engine);
    answerWithFile(engine);
    await user.keyboard(OPEN_SETTINGS);
    expect(screen.getByRole("heading", { name: "Settings", level: 2 })).toBeTruthy();
    await user.keyboard(keys);
    expect(engine.backend.act).not.toHaveBeenCalled();
    expect(onActivate).not.toHaveBeenCalled();
    expect(screen.queryByRole("menu")).toBeNull();
    expect(screen.queryByRole("region", { name: "Preview" })).toBeNull();
  });

  it("the footer says Esc back, not Esc close", async () => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    await mount(engine);
    await user.keyboard(OPEN_SETTINGS);
    const footer = document.querySelector(".footer")!;
    expect(footer.textContent).toContain("Esc back");
    expect(footer.textContent).not.toContain("Esc close");
  });
});

describe("result keys with the welcome on screen", () => {
  it.each(RESULT_KEYS)("%s acts on nothing and draws no preview", async (_label, keys) => {
    const engine = fakeEngine({ folders: [] });
    const user = userEvent.setup();
    const onActivate = await mount(engine);
    answerWithFile(engine);
    expect(await screen.findByRole("heading", { name: "Choose what to search", level: 2 })).toBeTruthy();
    await user.keyboard(keys);
    expect(engine.backend.act).not.toHaveBeenCalled();
    expect(onActivate).not.toHaveBeenCalled();
    expect(screen.queryByRole("menu")).toBeNull();
    expect(screen.queryByRole("region", { name: "Preview" })).toBeNull();
  });

  it("Enter from the welcome does not launch the app even without onActivate", async () => {
    const engine = fakeEngine({ folders: [] });
    const user = userEvent.setup();
    await mount(engine);
    answerWithFile(engine);
    await screen.findByRole("heading", { name: "Choose what to search", level: 2 });
    await user.keyboard("{Enter}");
    expect(engine.backend.act).not.toHaveBeenCalled();
  });

  it("typing shows results and hides the welcome; an empty box brings it back", async () => {
    const engine = fakeEngine({ folders: [] });
    const user = userEvent.setup();
    await mount(engine);
    expect(await screen.findByRole("heading", { name: "Choose what to search", level: 2 })).toBeTruthy();
    await user.type(screen.getByRole("combobox"), "notes");
    expect(screen.queryByRole("heading", { name: "Choose what to search", level: 2 })).toBeNull();
    answerWithFile(engine);
    expect(await screen.findByText("notes.txt")).toBeTruthy();
    await user.clear(screen.getByRole("combobox"));
    expect(await screen.findByRole("heading", { name: "Choose what to search", level: 2 })).toBeTruthy();
  });
});

describe("with the preview pane open", () => {
  it("Enter still opens the selected file, and Ctrl+I closes the pane", async () => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    const onActivate = await mount(engine);
    answerWithFile(engine);
    await screen.findByText("notes.txt");
    await user.keyboard("{Control>}i{/Control}");
    expect(screen.getByRole("region", { name: "Preview" })).toBeTruthy();
    await user.click(screen.getByRole("combobox"));
    await user.keyboard("{Enter}");
    expect(onActivate).toHaveBeenCalledTimes(1);
    await user.keyboard("{Control>}i{/Control}");
    expect(screen.queryByRole("region", { name: "Preview" })).toBeNull();
  });
});

describe("a focused control keeps its keys", () => {
  it.each(RESULT_KEYS.slice(1))("%s on the footer button acts on nothing", async (_label, keys) => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    await mount(engine);
    answerWithFile(engine);
    await screen.findByText("notes.txt");
    screen.getByRole("button", { name: "Settings" }).focus();
    await user.keyboard(keys);
    expect(engine.backend.act).not.toHaveBeenCalled();
    expect(screen.queryByRole("menu")).toBeNull();
  });
});

describe("the action menu and settings", () => {
  it("opening settings closes an open menu", async () => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    await mount(engine);
    answerWithFile(engine);
    await screen.findByText("notes.txt");
    await user.click(screen.getByRole("combobox"));
    await user.keyboard("{Control>}k{/Control}");
    expect(screen.getByRole("menu")).toBeTruthy();
    await user.keyboard(OPEN_SETTINGS);
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("showing the launcher closes an open menu", async () => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    await mount(engine);
    answerWithFile(engine);
    await screen.findByText("notes.txt");
    await user.click(screen.getByRole("combobox"));
    await user.keyboard("{Control>}k{/Control}");
    expect(screen.getByRole("menu")).toBeTruthy();
    act(() => engine.show());
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("showing the launcher starts again in the All view", async () => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    await mount(engine);
    answerWithFile(engine);
    await user.keyboard("{Control>}3{/Control}");
    expect(screen.getByRole("tab", { name: /^Files/ }).getAttribute("aria-selected")).toBe("true");
    act(() => engine.show());
    expect(screen.getByRole("tab", { name: /^All/ }).getAttribute("aria-selected")).toBe("true");
  });

  it("showing the launcher while settings are open closes them and selects the typed text", async () => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    await mount(engine);
    await user.type(screen.getByRole("combobox"), "doc");
    await user.keyboard(OPEN_SETTINGS);
    expect(screen.getByRole("heading", { name: "Settings", level: 2 })).toBeTruthy();
    act(() => engine.show());
    const box = screen.getByRole("combobox") as HTMLInputElement;
    expect(screen.queryByRole("heading", { name: "Settings", level: 2 })).toBeNull();
    expect(document.activeElement).toBe(box);
    expect(box.selectionStart).toBe(0);
    expect(box.selectionEnd).toBe(3);
  });
});
