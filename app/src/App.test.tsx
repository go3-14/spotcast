import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import type { Backend } from "./backend";

function fakeBackend() {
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
  };
  return { backend, calls, show: () => shown?.() };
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
    const input = screen.getByRole("textbox") as HTMLInputElement;
    await userEvent.type(input, "report");
    input.blur();
    expect(document.activeElement).not.toBe(input);
    act(() => show());
    expect(document.activeElement).toBe(input);
    expect(input.selectionStart).toBe(0);
    expect(input.selectionEnd).toBe("report".length);
  });

  it("reports a painted frame after two animation frames", async () => {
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
