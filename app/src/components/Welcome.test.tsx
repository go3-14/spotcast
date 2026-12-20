import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { EngineApi } from "../engine";
import { fakeEngine, HOME } from "../testing/fakeEngine";
import { Welcome } from "./Welcome";

afterEach(cleanup);

async function show(engine: ReturnType<typeof fakeEngine>, onLeave = vi.fn(), onStarting = vi.fn()) {
  const api = new EngineApi(engine.backend);
  await act(async () => {
    render(<Welcome api={api} home={HOME} onStarting={onStarting} onLeave={onLeave} />);
  });
  await screen.findByRole("checkbox", { name: /Documents/ });
  return { onLeave };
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
    const { onLeave } = await show(engine);
    expect(engine.calls.some((c) => c.type === "add_folder")).toBe(false);
    await user.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(onLeave).toHaveBeenCalled());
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

  it("Enter in the path field adds the path, as its Add button does", async () => {
    const engine = fakeEngine();
    const user = userEvent.setup();
    await show(engine);
    await user.type(screen.getByLabelText("Another folder"), "~/Projects{Enter}");
    expect(box(new RegExp(`${HOME}/Projects`))).toHaveProperty("checked", true);
  });

  it("stays while a folder is refused, tries every folder, lists the refusal and locks the added ones", async () => {
    const engine = fakeEngine();
    engine.refuseNext("add_folder", "That folder is inside a folder you chose already.");
    const user = userEvent.setup();
    const { onLeave } = await show(engine);
    await user.click(screen.getByRole("button", { name: "Start" }));
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText(`${HOME}/Documents`)).toBeTruthy();
    expect(within(alert).getByText("That folder is inside a folder you chose already.")).toBeTruthy();
    // The other three were tried and added; they are unticked and locked.
    expect(engine.state.folders.map((f) => f.path)).toEqual([
      `${HOME}/Pictures`,
      `${HOME}/Downloads`,
      `${HOME}/Desktop`,
    ]);
    expect(box(/Pictures/)).toHaveProperty("disabled", true);
    expect(box(/Pictures/)).toHaveProperty("checked", false);
    expect(onLeave).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Continue to search" })).toBeTruthy();

    // A second Start sends only the refused folder again.
    await user.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(onLeave).toHaveBeenCalled());
    expect(engine.calls.filter((c) => c.type === "add_folder").map((c) => c.path)).toEqual([
      `${HOME}/Documents`,
      `${HOME}/Pictures`,
      `${HOME}/Downloads`,
      `${HOME}/Desktop`,
      `${HOME}/Documents`,
    ]);
  });

  it("Continue to search leaves the welcome even though some folders failed", async () => {
    const engine = fakeEngine();
    engine.refuseNext("add_folder", "No.");
    const user = userEvent.setup();
    const { onLeave } = await show(engine);
    await user.click(screen.getByRole("button", { name: "Start" }));
    await user.click(await screen.findByRole("button", { name: "Continue to search" }));
    expect(onLeave).toHaveBeenCalled();
  });
});
