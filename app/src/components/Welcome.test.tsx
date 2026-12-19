import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { EngineApi } from "../engine";
import { fakeEngine, HOME } from "../testing/fakeEngine";
import { Welcome } from "./Welcome";

afterEach(cleanup);

async function show(engine: ReturnType<typeof fakeEngine>, onStarted = vi.fn()) {
  const api = new EngineApi(engine.backend);
  await act(async () => {
    render(<Welcome api={api} home={HOME} onStarted={onStarted} />);
  });
  await screen.findByRole("checkbox", { name: /Documents/ });
  return { onStarted };
}

const box = (name: RegExp) => screen.getByRole("checkbox", { name });

describe("Welcome", () => {
  it("says what to choose, with the suggestions ticked as they should be and a privacy sentence", async () => {
    await show(fakeEngine());
    expect(screen.getByRole("heading", { name: "Choose what to search" })).toBeTruthy();
    expect(box(/Documents/)).toHaveProperty("checked", true);
    expect(box(/Pictures/)).toHaveProperty("checked", true);
    expect(box(/Downloads/)).toHaveProperty("checked", true);
    expect(box(/Desktop/)).toHaveProperty("checked", true);
    expect(box(/^Home/)).toHaveProperty("checked", false);
    expect(screen.getByText("Everything stays on this computer. Files are only read, never changed.")).toBeTruthy();
  });

  it("starts by adding the ticked folders, and nothing before", async () => {
    const engine = fakeEngine();
    const user = userEvent.setup();
    const { onStarted } = await show(engine);
    expect(engine.calls.some((c) => c.type === "add_folder")).toBe(false);
    await user.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(onStarted).toHaveBeenCalled());
    expect(engine.state.folders.map((f) => f.path)).toEqual([
      `${HOME}/Documents`,
      `${HOME}/Pictures`,
      `${HOME}/Downloads`,
      `${HOME}/Desktop`,
    ]);
  });

  it("greys the other folders when home is ticked, and adds only home", async () => {
    const engine = fakeEngine();
    const user = userEvent.setup();
    await show(engine);
    await user.click(box(/^Home/));
    expect(box(/Documents/)).toHaveProperty("disabled", true);
    expect(box(/Pictures/)).toHaveProperty("disabled", true);
    expect(screen.getByText("Home already includes the other folders, so only Home is searched.")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(engine.state.folders.map((f) => f.path)).toEqual([HOME]));
  });

  it("does not start with nothing ticked", async () => {
    const engine = fakeEngine();
    const user = userEvent.setup();
    await show(engine);
    for (const name of [/Documents/, /Pictures/, /Downloads/, /Desktop/]) await user.click(box(name));
    expect(screen.getByRole("button", { name: "Start" })).toHaveProperty("disabled", true);
  });

  it("takes a typed path, with ~, and refuses a relative one", async () => {
    const engine = fakeEngine();
    const user = userEvent.setup();
    await show(engine);
    await user.type(screen.getByLabelText("Another folder"), "notes");
    await user.click(screen.getByRole("button", { name: "Add" }));
    expect(screen.getByText("Start the path with / or ~/, for example ~/Documents.")).toBeTruthy();
    await user.clear(screen.getByLabelText("Another folder"));
    await user.type(screen.getByLabelText("Another folder"), "~/Projects");
    await user.click(screen.getByRole("button", { name: "Add" }));
    expect(box(new RegExp(`${HOME}/Projects`))).toHaveProperty("checked", true);
  });

  it("shows the engine's words when it refuses, and stays usable", async () => {
    const engine = fakeEngine();
    engine.refuseNext("add_folder", "That folder is inside a folder you chose already.");
    const user = userEvent.setup();
    await show(engine);
    await user.click(screen.getByRole("button", { name: "Start" }));
    expect(await screen.findByText("That folder is inside a folder you chose already.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Start" })).toHaveProperty("disabled", false);
  });
});
