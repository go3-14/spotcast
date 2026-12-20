import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { fakeEngine, HOME } from "./testing/fakeEngine";
import type { WireReply } from "./results";

afterEach(cleanup);

const folders = [{ id: 1, path: `${HOME}/Documents`, state: "ready", added_at: 0 }];

// Results with one app, so that a selected row exists.
function withApp(engine: ReturnType<typeof fakeEngine>) {
  const g = engine.searches.at(-1)?.generation ?? 1;
  const reply: WireReply = {
    generation: g,
    complete: true,
    apps: [{ id: "x.desktop", name: "Xed", name_parts: [{ text: "Xed" }] }],
    items: [],
    photos: [],
  };
  act(() => engine.reply(reply));
}

async function mount(engine: ReturnType<typeof fakeEngine>, onActivate = vi.fn()) {
  await act(async () => {
    render(<App backend={engine.backend} onActivate={onActivate} />);
  });
  act(() => engine.show());
  return onActivate;
}

describe("keys belong to the focused control", () => {
  it("Enter on a focused footer button presses the button, not the selected result", async () => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    const onActivate = await mount(engine);
    withApp(engine);
    await screen.findByText("Xed");
    const button = screen.getByRole("button", { name: "Settings" });
    button.focus();
    await user.keyboard("{Enter}");
    expect(onActivate).not.toHaveBeenCalled();
    expect(await screen.findByRole("heading", { name: "Settings", level: 2 })).toBeTruthy();
  });

  it("Enter in the search input still activates the selected result", async () => {
    const engine = fakeEngine({ folders });
    const user = userEvent.setup();
    const onActivate = await mount(engine);
    withApp(engine);
    await screen.findByText("Xed");
    await user.click(screen.getByRole("combobox"));
    await user.keyboard("{Enter}");
    expect(onActivate).toHaveBeenCalledTimes(1);
  });

  it("with the welcome shown, Enter in the empty box activates nothing and the box is not expanded", async () => {
    const engine = fakeEngine({ folders: [] });
    const user = userEvent.setup();
    const onActivate = await mount(engine);
    withApp(engine);
    expect(await screen.findByRole("heading", { name: "Choose what to search" })).toBeTruthy();
    const input = screen.getByRole("combobox");
    await user.click(input);
    await user.keyboard("{Enter}");
    expect(onActivate).not.toHaveBeenCalled();
    expect(input.getAttribute("aria-expanded")).toBe("false");
    expect(input.getAttribute("aria-activedescendant")).toBeNull();
  });

  it("showing the launcher while settings are open closes them and focuses the search box", async () => {
    const engine = fakeEngine({ folders });
    await mount(engine);
    fireEvent.keyDown(window, { key: ",", ctrlKey: true });
    expect(await screen.findByRole("heading", { name: "Settings", level: 2 })).toBeTruthy();
    act(() => engine.show());
    await waitFor(() => expect(screen.queryByRole("heading", { name: "Settings", level: 2 })).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("combobox"));
  });
});
