import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { fakeEngine, HOME } from "./testing/fakeEngine";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const statusCalls = (engine: ReturnType<typeof fakeEngine>) => engine.calls.filter((c) => c.type === "status").length;

async function mount(engine: ReturnType<typeof fakeEngine>) {
  await act(async () => {
    render(<App backend={engine.backend} />);
  });
}

describe("the launcher's settings, status and first run", () => {
  it("polls the status only while the window is visible, and not after it is hidden", async () => {
    vi.useFakeTimers();
    const engine = fakeEngine({ folders: [{ id: 1, path: `${HOME}/Documents`, state: "ready", added_at: 0 }] });
    await mount(engine);
    expect(statusCalls(engine)).toBe(0);

    act(() => engine.show());
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(statusCalls(engine)).toBe(1);

    // Nothing goes on for now, but the next poll sees work: every 10 s, then every 2 s.
    engine.setStatus({ progress: { text: { done: 0, left: 5 }, photos: { done: 0, left: 0 } } });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10000);
    });
    expect(statusCalls(engine)).toBe(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(statusCalls(engine)).toBe(3);

    // Hidden with Escape: no more requests at all.
    fireEvent.keyDown(window, { key: "Escape" });
    const before = statusCalls(engine);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60000);
    });
    expect(statusCalls(engine)).toBe(before);
    expect(engine.backend.hide).toHaveBeenCalledTimes(1);
  });

  it("shows the status line in the footer", async () => {
    const engine = fakeEngine({
      folders: [{ id: 1, path: `${HOME}/Documents`, state: "ready", added_at: 0 }],
      status: { progress: { text: { done: 900, left: 1240, seconds_left: 240 }, photos: { done: 0, left: 0 } } },
    });
    await mount(engine);
    act(() => engine.show());
    expect(await screen.findByText("Indexing: 1,240 files left, about 4 minutes")).toBeTruthy();
  });

  it("does not show the welcome while the engine is down, and says it is not running", async () => {
    const engine = fakeEngine();
    engine.setDown(true);
    await mount(engine);
    act(() => engine.setEngine({ connected: false, message: "The search engine is not running." }));
    act(() => engine.show());
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByRole("heading", { name: "Choose what to search" })).toBeNull();
    expect(screen.getByText(/The search engine is not running/)).toBeTruthy();
  });

  it("shows the welcome on a fresh engine with no folders, and results again once the user types", async () => {
    const engine = fakeEngine({ folders: [] });
    const user = userEvent.setup();
    await mount(engine);
    act(() => engine.show());
    expect(await screen.findByRole("heading", { name: "Choose what to search" })).toBeTruthy();
    expect(engine.state.folders).toEqual([]);
    await user.type(screen.getByRole("combobox"), "report");
    await waitFor(() => expect(screen.queryByRole("heading", { name: "Choose what to search" })).toBeNull());
  });

  it("gives the search box the focus after Start", async () => {
    const engine = fakeEngine({ folders: [] });
    const user = userEvent.setup();
    await act(async () => {
      render(<App backend={engine.backend} />);
    });
    act(() => engine.show());
    const start = await screen.findByRole("button", { name: "Start" });
    await user.click(start);
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("combobox")));
  });

  it("searches while indexing goes on", async () => {
    const engine = fakeEngine({
      folders: [{ id: 1, path: `${HOME}/Documents`, state: "ready", added_at: 0 }],
      status: { progress: { text: { done: 0, left: 1240 }, photos: { done: 0, left: 0 } } },
    });
    const user = userEvent.setup();
    await mount(engine);
    act(() => engine.show());
    await user.type(screen.getByRole("combobox"), "budget");
    expect(engine.searches.at(-1)?.query).toBe("budget");
  });

  it("opens settings with Ctrl+, and closes them with Escape without hiding the window", async () => {
    const engine = fakeEngine({ folders: [{ id: 1, path: `${HOME}/Documents`, state: "ready", added_at: 0 }] });
    await mount(engine);
    act(() => engine.show());
    fireEvent.keyDown(window, { key: ",", ctrlKey: true });
    expect(await screen.findByRole("heading", { name: "Settings", level: 2 })).toBeTruthy();
    await waitFor(() => expect(document.activeElement?.textContent).toBe("Settings"));
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("heading", { name: "Settings", level: 2 })).toBeNull();
    expect(engine.backend.hide).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(screen.getByRole("combobox"));
  });

  it("opens and closes settings from the footer button", async () => {
    const engine = fakeEngine({ folders: [{ id: 1, path: `${HOME}/Documents`, state: "ready", added_at: 0 }] });
    const user = userEvent.setup();
    await mount(engine);
    act(() => engine.show());
    await user.click(screen.getByRole("button", { name: "Settings" }));
    expect(await screen.findByRole("heading", { name: "Settings", level: 2 })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.queryByRole("heading", { name: "Settings", level: 2 })).toBeNull();
  });
});
