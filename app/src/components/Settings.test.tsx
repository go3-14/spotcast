import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { EngineApi, type Folder, type StatusInfo } from "../engine";
import { fakeEngine, HOME, makeStatus } from "../testing/fakeEngine";
import type { Live } from "../useLive";
import { Settings } from "./Settings";

afterEach(cleanup);

const folder = (id: number, path: string, state = "ready"): Folder => ({ id, path, state, added_at: 0 });

function live(status: StatusInfo | null = makeStatus({ folders: 1 }), refresh = vi.fn()): Live {
  return { status, settings: null, refresh };
}

async function open(engine: ReturnType<typeof fakeEngine>, status = makeStatus({ folders: 1 }), onClose = vi.fn(), contents = true) {
  const api = new EngineApi(engine.backend);
  const refresh = vi.fn();
  await act(async () => {
    render(<Settings api={api} home={HOME} live={live(status, refresh)} onClose={onClose} />);
  });
  await waitFor(() => expect(screen.getByRole("switch", { name: "Text inside files" }).getAttribute("aria-checked")).toBe(String(contents)));
  return { onClose, refresh };
}

describe("Settings", () => {
  it("takes the focus on its heading and says where to start at login", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    await open(engine);
    expect(document.activeElement).toBe(screen.getByRole("heading", { name: "Settings", level: 2 }));
    expect(screen.getByText(/spotcast service install/)).toBeTruthy();
  });

  it("Enter in the folder field adds the folder, as its Add button does", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    const user = userEvent.setup();
    await open(engine);
    await user.type(screen.getByLabelText("Folder to search"), "~/Projects{Enter}");
    await waitFor(() => expect(engine.state.folders.map((f) => f.path)).toContain(`${HOME}/Projects`));
  });

  it("Enter in the excluded field adds the excluded folder", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    const user = userEvent.setup();
    await open(engine);
    await user.type(screen.getByLabelText("Folder to leave out"), "~/Documents/cache{Enter}");
    await waitFor(() => expect(engine.state.settings.excluded).toEqual([`${HOME}/Documents/cache`]));
  });

  it("asks the live status to refresh once a change is confirmed", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)], settings: { contents: true } });
    const user = userEvent.setup();
    const { refresh } = await open(engine);
    await user.click(screen.getByRole("switch", { name: "Text inside files" }));
    await waitFor(() => expect(engine.state.settings.contents).toBe(false));
    await waitFor(() => expect(refresh).toHaveBeenCalled());
  });

  it("does not say Copied when the copy fails; it selects the command instead", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    const user = userEvent.setup();
    await open(engine, makeStatus({ folders: 1, photos: { indexed: 0, waiting: 0, model: "missing" } }));
    // No clipboard at all in this window.
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
    try {
      await user.click(screen.getByRole("button", { name: "Copy command" }));
      expect(screen.queryByText("Copied")).toBeNull();
      expect(screen.getByRole("status").textContent).toMatch(/selected/);
      expect(window.getSelection()?.toString()).toBe("spotcast photos setup");
    } finally {
      Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("lists folders with their state in plain words, and asks once before removing", async () => {
    const engine = fakeEngine({
      folders: [folder(1, `${HOME}/Documents`), folder(2, "/mnt/usb", "unavailable"), folder(3, "/data/x", "emptied")],
    });
    const user = userEvent.setup();
    await open(engine);
    expect(screen.getByText("Ready")).toBeTruthy();
    expect(screen.getByText("Not reachable")).toBeTruthy();
    expect(screen.getByText("Looks empty")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: `Remove ${HOME}/Documents` }));
    expect(screen.getByText("Stop searching this folder? Your files are not touched.")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Keep it" }));
    expect(engine.state.folders).toHaveLength(3);
    await user.click(screen.getByRole("button", { name: `Remove ${HOME}/Documents` }));
    await user.click(screen.getByRole("button", { name: "Stop searching" }));
    await waitFor(() => expect(engine.state.folders.map((f) => f.path)).not.toContain(`${HOME}/Documents`));
  });

  it("adds a typed path, with ~ taken as the home folder", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    const user = userEvent.setup();
    await open(engine);
    await user.type(screen.getByLabelText("Folder to search"), "~/Projects");
    await user.click(screen.getByRole("button", { name: "Add folder to search" }));
    await waitFor(() => expect(engine.state.folders.map((f) => f.path)).toContain(`${HOME}/Projects`));
  });

  it("shows the engine's overlap refusal under the folder field when home is added beside other folders", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    const user = userEvent.setup();
    await open(engine);
    await user.type(screen.getByLabelText("Folder to search"), "~");
    await user.click(screen.getByRole("button", { name: "Add folder to search" }));
    expect(await screen.findByText("That folder holds other folders you chose. Remove them first.")).toBeTruthy();
    expect(engine.state.folders.map((f) => f.path)).toEqual([`${HOME}/Documents`]);
  });

  it("offers the suggested folders that are not chosen yet", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    await open(engine);
    expect(await screen.findByRole("button", { name: "Add Pictures" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Add Documents" })).toBeNull();
  });

  it("switches text and photos on and off, and reverts a refused switch with the engine's words", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)], settings: { contents: true, photos: true } });
    const user = userEvent.setup();
    await open(engine);
    const contents = screen.getByRole("switch", { name: "Text inside files" });
    await user.click(contents);
    await waitFor(() => expect(engine.state.settings.contents).toBe(false));
    expect(contents.getAttribute("aria-checked")).toBe("false");

    engine.refuseNext("change_settings", "Photos cannot be switched on right now.");
    await user.click(screen.getByRole("switch", { name: "Photos by description" }));
    expect(await screen.findByText("Photos cannot be switched on right now.")).toBeTruthy();
    expect(screen.getByRole("switch", { name: "Photos by description" }).getAttribute("aria-checked")).toBe("true");
  });

  it("explains the photo model and copies the command", async () => {
    const writeText = vi.fn(async () => {});
    try {
      const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
      const user = userEvent.setup();
      // After setup, which installs its own clipboard.
      Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
      await open(engine, makeStatus({ folders: 1, photos: { indexed: 0, waiting: 0, model: "missing" } }));
      expect(
        screen.getByText(
          (_, el) =>
            el?.tagName === "P" &&
            el.textContent === "Photos by description need a one-time download of about 690 MB. Run spotcast photos setup in a terminal.",
        ),
      ).toBeTruthy();
      await user.click(screen.getByRole("button", { name: "Copy command" }));
      expect(writeText).toHaveBeenCalledWith("spotcast photos setup");
    } finally {
      Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("shows Saving while an excluded folder is saved, and keeps the form usable", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    const user = userEvent.setup();
    await open(engine);
    const release = engine.holdNext("change_settings");
    await user.type(screen.getByLabelText("Folder to leave out"), "~/Documents/cache");
    await user.click(screen.getByRole("button", { name: "Add folder to leave out" }));
    expect(await screen.findByText("Saving…")).toBeTruthy();
    expect(screen.getByLabelText("Folder to leave out")).toHaveProperty("disabled", false);
    release();
    await waitFor(() => expect(screen.queryByText("Saving…")).toBeNull());
    expect(engine.state.settings.excluded).toEqual([`${HOME}/Documents/cache`]);
    expect(screen.getByText(`${HOME}/Documents/cache`)).toBeTruthy();
  });

  it("sets the index size limit in megabytes, refuses a small one at once, and removes the limit", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    const user = userEvent.setup();
    await open(engine);
    await user.type(screen.getByLabelText("Limit in megabytes"), "50");
    await user.click(screen.getByRole("button", { name: "Set limit" }));
    expect(screen.getByText(/at least 100/)).toBeTruthy();
    expect(engine.calls.some((c) => c.type === "change_settings")).toBe(false);

    await user.clear(screen.getByLabelText("Limit in megabytes"));
    await user.type(screen.getByLabelText("Limit in megabytes"), "2000{Enter}");
    await waitFor(() => expect(engine.state.settings.max_index_mb).toBe(2000));
    expect(screen.queryByText(/at least 100/)).toBeNull();

    await user.click(screen.getByRole("button", { name: "No limit" }));
    await waitFor(() => expect(engine.state.settings.max_index_mb).toBeNull());
  });

  it("shows the index size with its limit, and the engine's sentence about the full index", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)], settings: { max_index_mb: 100 } });
    const sentence = "The index has reached its limit of 100 MB, so new files are found by name only. Raise the limit in the settings, or remove a folder.";
    const status = makeStatus({ folders: 1, index: { bytes: 101 * 1048576, limit: 100 * 1048576, full: true }, problems: [sentence] });
    await open(engine, status);
    expect(screen.getByText("Index size: 101 MB of 100 MB")).toBeTruthy();
    expect(screen.getByText(sentence)).toBeTruthy();
  });

  it("chooses the battery behaviour with a radio group", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)], settings: { battery: "slow" } });
    const user = userEvent.setup();
    await open(engine);
    expect(screen.getByRole("radio", { name: "Slow down" })).toHaveProperty("checked", true);
    await user.click(screen.getByRole("radio", { name: "Carry on" }));
    await waitFor(() => expect(engine.state.settings.battery).toBe("normal"));
    expect(screen.getByRole("radio", { name: "Carry on" })).toHaveProperty("checked", true);
  });

  it("pauses and resumes, and lists up to 50 unreadable files", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    engine.state.failures = [{ file_id: 9, path: `${HOME}/Documents/broken.txt`, job: "text", attempts: 4, error: "the file could not be read" }];
    const user = userEvent.setup();
    const refresh = vi.fn();
    const api = new EngineApi(engine.backend);
    await act(async () => {
      render(
        <Settings
          api={api}
          home={HOME}
          live={live(makeStatus({ folders: 1, failed: 1 }), refresh)}
          onClose={vi.fn()}
        />,
      );
    });
    await user.click(await screen.findByRole("button", { name: "Pause" }));
    expect(engine.calls.some((c) => c.type === "pause")).toBe(true);
    expect(refresh).toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Show" }));
    expect(await screen.findByText(`${HOME}/Documents/broken.txt`)).toBeTruthy();
    expect(engine.calls).toContainEqual({ type: "failures", limit: 50 });
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(engine.calls.some((c) => c.type === "retry_failed")).toBe(true);
  });

  it("says so when the engine is not running, and does not invent progress", async () => {
    const engine = fakeEngine();
    engine.setDown(true);
    const api = new EngineApi(engine.backend);
    await act(async () => {
      render(<Settings api={api} home={HOME} live={live(null)} onClose={vi.fn()} />);
    });
    expect((await screen.findAllByText(/The search engine is not running/)).length).toBeGreaterThan(0);
    expect(screen.getByText(/nothing is known about progress/)).toBeTruthy();
  });

  it("goes back to the search with its button", async () => {
    const engine = fakeEngine({ folders: [folder(1, `${HOME}/Documents`)] });
    const user = userEvent.setup();
    const { onClose } = await open(engine);
    await user.click(screen.getByRole("button", { name: "Back to search" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  describe("text in pictures, per folder", () => {
    const pictures = (id: number, path: string, on: boolean | undefined): Folder =>
      ({ id, path, state: "ready", added_at: 0, read_images: on }) as Folder;
    const box = (path: string) => screen.getByRole("checkbox", { name: `Read text in pictures and scans in ${path}` });

    it("turns it on, and the folder then says so", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, false)] });
      const user = userEvent.setup();
      const { refresh } = await open(engine);
      expect((box(`${HOME}/Pictures`) as HTMLInputElement).checked).toBe(false);
      await user.click(box(`${HOME}/Pictures`));
      await waitFor(() => expect(engine.state.folders[0]?.read_images).toBe(true));
      await waitFor(() => expect((box(`${HOME}/Pictures`) as HTMLInputElement).checked).toBe(true));
      expect(refresh).toHaveBeenCalled();
    });

    it("turns it off", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, true)] });
      const user = userEvent.setup();
      await open(engine);
      await user.click(box(`${HOME}/Pictures`));
      await waitFor(() => expect(engine.state.folders[0]?.read_images).toBe(false));
      await waitFor(() => expect((box(`${HOME}/Pictures`) as HTMLInputElement).checked).toBe(false));
    });

    it("keeps the old state and shows the engine's sentence when it refuses", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, false)] });
      const user = userEvent.setup();
      await open(engine);
      engine.refuseNext("set_folder", "The reader could not be switched on.");
      await user.click(box(`${HOME}/Pictures`));
      expect(await screen.findByRole("alert")).toBeTruthy();
      expect(screen.getByText("The reader could not be switched on.")).toBeTruthy();
      expect((box(`${HOME}/Pictures`) as HTMLInputElement).checked).toBe(false);
      expect(engine.state.folders[0]?.read_images).toBe(false);
    });

    it("is disabled while the request runs", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, false)] });
      const user = userEvent.setup();
      await open(engine);
      const release = engine.holdNext("set_folder");
      await user.click(box(`${HOME}/Pictures`));
      await waitFor(() => expect((box(`${HOME}/Pictures`) as HTMLInputElement).disabled).toBe(true));
      await act(async () => release());
      await waitFor(() => expect((box(`${HOME}/Pictures`) as HTMLInputElement).disabled).toBe(false));
    });

    it("treats a folder with no read_images field from an older engine as off", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, undefined)] });
      await open(engine);
      expect((box(`${HOME}/Pictures`) as HTMLInputElement).checked).toBe(false);
    });

    it("gives every folder path its full text as a title, for a path that is cut short", async () => {
      const long = `${HOME}/projects/client-archive-2026/quarterly-reports/finance/long-folder-name`;
      const engine = fakeEngine({ folders: [pictures(1, long, false)] });
      await open(engine);
      const shown = screen.getByText(long);
      expect(shown.getAttribute("title")).toBe(long);
    });

    it("keeps the checkbox label as one row of its own, in the launcher's stylesheet", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, false)] });
      await open(engine);
      const label = box(`${HOME}/Pictures`).closest("label");
      expect(label?.className).toBe("read-images");
    });

    it("shows the reader note with photos off when scans are waiting", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, true)], settings: { photos: false, contents: true } });
      await open(engine, makeStatus({ folders: 1, image_text: { waiting: 3, folders: 1, model: "missing" } }));
      expect(screen.getByText(/needs a reader, which is not installed/)).toBeTruthy();
    });

    it("hides the reader note with photos off when nothing is waiting", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, true)], settings: { photos: false, contents: true } });
      await open(engine, makeStatus({ folders: 1, image_text: { waiting: 0, folders: 1, model: "missing" } }));
      expect(screen.queryByText(/needs a reader, which is not installed/)).toBeNull();
    });

    it("hides the reader note with contents off, even when photos are on and pictures wait", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, true)], settings: { photos: true, contents: false } });
      await open(engine, makeStatus({ folders: 1, image_text: { waiting: 2, folders: 1, model: "missing" } }), undefined, false);
      expect(screen.queryByText(/needs a reader, which is not installed/)).toBeNull();
    });

    it("says what removing the text costs, in one quiet line", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, true)] });
      await open(engine);
      expect(screen.getByText(/Switching this off removes the text already read/)).toBeTruthy();
    });

    it("says to run spotcast ocr setup when the reader is missing and the kinds are on", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, true)] });
      await open(engine, makeStatus({ folders: 1, image_text: { waiting: 2, folders: 1, model: "missing" } }));
      expect(screen.getByText(/spotcast ocr setup/)).toBeTruthy();
    });

    it("does not say so while photos or contents are off", async () => {
      const engine = fakeEngine({ folders: [pictures(1, `${HOME}/Pictures`, true)], settings: { photos: false } });
      await open(engine, makeStatus({ folders: 1, image_text: { waiting: 0, folders: 1, model: "missing" } }));
      expect(screen.queryByText(/spotcast ocr setup/)).toBeNull();
    });
  });
});
