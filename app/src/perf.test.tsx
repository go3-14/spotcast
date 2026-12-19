import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { App } from "./App";
import type { Backend } from "./backend";
import type { WireFile, WireReply } from "./results";

afterEach(cleanup);

const file = (id: number, photo: boolean): WireFile => ({
  id,
  path: `/home/u/docs/some/deeper/folder/${photo ? "photo" : "report"}-${id}.${photo ? "jpg" : "txt"}`,
  name: `${photo ? "photo" : "report"}-${id}.${photo ? "jpg" : "txt"}`,
  kind: photo ? "photo" : "text",
  reason: photo ? "looks_like" : "contents",
  name_parts: [{ text: "re", hit: true }, { text: `port-${id}.txt` }],
  snippet_parts: photo ? [] : [{ text: "some text with " }, { text: "report", hit: true }, { text: " inside" }],
  line: 12,
});

// Not a pass or fail test of speed in a browser: jsdom is slower than WebKit. It prints
// the time of one reducer and render pass, and fails only if that is absurd.
it("renders 200 files and 200 photos in one pass", async () => {
  let push: ((r: WireReply) => void) | undefined;
  const backend: Backend = {
    onShown: async () => () => {},
    hide: async () => {},
    pageReady: async () => {},
    painted: async () => {},
    search: async () => {},
    onResults: async (cb) => {
      push = cb;
      return () => {};
    },
    onEngineState: async () => () => {},
    engineState: async () => ({ connected: true }),
    home: async () => "/home/u",
    request: async () => ({}),
    resultsPainted: async () => {},
    act: async () => {},
    preview: () => new Promise<never>(() => {}),
  };
  let gen = 0;
  await act(async () => {
    render(<App backend={{ ...backend, search: async (_q, g) => void (gen = g) }} />);
  });
  const reply = (n: number): WireReply => ({
    generation: gen,
    complete: true,
    items: Array.from({ length: n }, (_, i) => file(i, false)),
    photos: Array.from({ length: n }, (_, i) => file(i, true)),
  });
  const times: number[] = [];
  let t = performance.now();
  await act(async () => push?.(reply(200)));
  times.push(performance.now() - t);
  // The same reply again: rows are unchanged, so nothing is drawn again.
  t = performance.now();
  await act(async () => push?.(reply(200)));
  times.push(performance.now() - t);
  t = performance.now();
  await act(async () => void fireEvent.keyDown(window, { key: "3", ctrlKey: true }));
  const files = performance.now() - t;
  t = performance.now();
  await act(async () => void fireEvent.keyDown(window, { key: "4", ctrlKey: true }));
  const photos = performance.now() - t;
  console.log(
    `PERF first reply, All view (6 files + 200 photos drawn): ${times[0]!.toFixed(1)} ms; same reply again: ${times[1]!.toFixed(1)} ms; Files view (200 rows): ${files.toFixed(1)} ms; Photos view (200 tiles): ${photos.toFixed(1)} ms`,
  );
  expect(times[0]).toBeLessThan(2000);
});
