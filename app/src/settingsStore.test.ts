import { waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { EngineApi } from "./engine";
import { fakeEngine, HOME } from "./testing/fakeEngine";
import { SettingsStore } from "./settingsStore";

async function setup(settings = {}) {
  const engine = fakeEngine({ settings });
  const store = new SettingsStore(new EngineApi(engine.backend));
  await store.load();
  return { engine, store };
}

const changes = (engine: ReturnType<typeof fakeEngine>) => engine.calls.filter((c) => c.type === "change_settings");

describe("SettingsStore", () => {
  it("shows a change at once, and marks the store as saving until the engine answers", async () => {
    const { engine, store } = await setup();
    const release = engine.holdNext("change_settings");
    store.change("photos", false);
    expect(store.getSnapshot().settings?.photos).toBe(false);
    expect(store.getSnapshot().saving).toBe(true);
    release();
    await waitFor(() => expect(store.getSnapshot().saving).toBe(false));
    expect(engine.state.settings.photos).toBe(false);
  });

  it("does not let a quick second change overwrite the first: the second sends only its own field", async () => {
    const { engine, store } = await setup({ battery: "slow", contents: true });
    const release = engine.holdNext("change_settings");
    store.change("battery", "pause");
    await waitFor(() => expect(changes(engine)).toHaveLength(1));
    store.change("contents", false);
    release();
    await waitFor(() => expect(changes(engine)).toHaveLength(2));
    await waitFor(() => expect(store.getSnapshot().saving).toBe(false));
    expect(changes(engine)[1]).toEqual({ type: "change_settings", contents: false });
    expect(engine.state.settings).toMatchObject({ battery: "pause", contents: false });
    expect(store.getSnapshot().settings).toMatchObject({ battery: "pause", contents: false });
  });

  it("sends the index limit as a number, and null for no limit, and keeps null when none is set", async () => {
    const { engine, store } = await setup();
    expect(store.getSnapshot().settings?.max_index_mb).toBeNull();
    store.changeIndexLimit(2000);
    await waitFor(() => expect(store.getSnapshot().saving).toBe(false));
    expect(changes(engine).at(-1)).toEqual({ type: "change_settings", max_index_mb: 2000 });
    expect(store.getSnapshot().settings?.max_index_mb).toBe(2000);
    store.changeIndexLimit(null);
    await waitFor(() => expect(store.getSnapshot().saving).toBe(false));
    expect(changes(engine).at(-1)).toEqual({ type: "change_settings", max_index_mb: null });
    expect(engine.state.settings.max_index_mb).toBeNull();
    expect(store.getSnapshot().settings?.max_index_mb).toBeNull();
  });

  it("builds the excluded list from the newest one, so a second add keeps the first", async () => {
    const { engine, store } = await setup();
    const release = engine.holdNext("change_settings");
    store.editExcluded((list) => [...list, `${HOME}/a`]);
    store.editExcluded((list) => [...list, `${HOME}/b`]);
    release();
    await waitFor(() => expect(store.getSnapshot().saving).toBe(false));
    expect(engine.state.settings.excluded).toEqual([`${HOME}/a`, `${HOME}/b`]);
    expect(changes(engine).at(-1)).toEqual({ type: "change_settings", excluded: [`${HOME}/a`, `${HOME}/b`] });
  });

  it("puts a refused setting back to the true state and shows the engine's words", async () => {
    const { engine, store } = await setup({ battery: "slow" });
    engine.refuseNext("change_settings", "The battery setting must be slow, pause or normal.");
    store.change("battery", "pause");
    await waitFor(() => expect(store.getSnapshot().saving).toBe(false));
    const view = store.getSnapshot();
    expect(view.settings?.battery).toBe("slow");
    expect(view.errors.battery).toBe("The battery setting must be slow, pause or normal.");
  });

  it("clears the error of a setting when it is changed again", async () => {
    const { engine, store } = await setup({ photos: true });
    engine.refuseNext("change_settings", "No.");
    store.change("photos", false);
    await waitFor(() => expect(store.getSnapshot().errors.photos).toBe("No."));
    store.change("photos", false);
    expect(store.getSnapshot().errors.photos).toBeUndefined();
    await waitFor(() => expect(store.getSnapshot().saving).toBe(false));
    expect(store.getSnapshot().settings?.photos).toBe(false);
  });

  it("says the engine is not running when loading fails", async () => {
    const engine = fakeEngine();
    engine.setDown(true);
    const store = new SettingsStore(new EngineApi(engine.backend));
    await store.load();
    expect(store.getSnapshot().settings).toBeNull();
    expect(store.getSnapshot().errors.load).toMatch(/not running/);
  });
});
