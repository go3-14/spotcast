import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Backend } from "../backend";
import { fileItem, type Item, type WireFile } from "../results";
import type { WirePreview, WireContent } from "../preview";
import { PreviewPane } from "./PreviewPane";

interface Asked {
  request: { fileId: number; path: string; line: number | null; page: number | null; maxPx: number };
  resolve: (preview: WirePreview) => void;
  reject: (error: unknown) => void;
}

/** A backend whose `preview` answers when the test says so. */
function fakeBackend() {
  const asked: Asked[] = [];
  const preview = vi.fn(
    (request: Asked["request"]) =>
      new Promise<WirePreview>((resolve, reject) => {
        asked.push({ request, resolve, reject });
      }),
  );
  const backend = { preview } as unknown as Backend;
  return { backend, preview, asked };
}

const wire = (id: number, name: string, extra: Partial<WireFile> = {}): WireFile => ({
  id,
  path: `/home/u/notes/${name}`,
  name,
  kind: "text",
  reason: "name",
  ...extra,
});

const item = (id: number, name = `n${id}.md`, extra: Partial<WireFile> = {}, photo = false): Item =>
  fileItem(wire(id, name, extra), photo ? "photo" : "file");

function preview(content: WireContent, extra: Partial<WirePreview> = {}): WirePreview {
  return {
    file_id: 1,
    path: "/home/u/notes/n1.md",
    name: "n1.md",
    kind: "markdown",
    size: 2_400_000,
    modified: Date.UTC(2026, 11, 19, 12) / 1000,
    exists: true,
    content,
    ...extra,
  };
}

const text = (body: string, first = 1, truncated = false): WireContent => ({
  type: "text",
  text: body,
  first_line: first,
  truncated,
});

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

/** Lets the 120 ms settle pass and a promise chain run. */
async function settle(ms = 130) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

describe("PreviewPane", () => {
  it("is a region labelled Preview", () => {
    const { backend } = fakeBackend();
    render(<PreviewPane backend={backend} item={item(1)} home="/home/u" />);
    expect(screen.getByRole("region", { name: "Preview" })).toBeTruthy();
  });

  it("asks 120 ms after the selection settles, with the result's line and the pixel size", async () => {
    const { backend, preview } = fakeBackend();
    render(<PreviewPane backend={backend} item={item(1, "n1.md", { reason: "contents", line: 7 })} home="/home/u" />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(119);
    });
    expect(preview).not.toHaveBeenCalled();
    await settle(1);
    expect(preview).toHaveBeenCalledTimes(1);
    expect(preview).toHaveBeenCalledWith({
      fileId: 1,
      path: "/home/u/notes/n1.md",
      line: 7,
      page: null,
      maxPx: 600,
    });
  });

  it("does not ask for a row the selection left within 120 ms", async () => {
    const { backend, preview } = fakeBackend();
    const view = render(<PreviewPane backend={backend} item={item(1)} home="/home/u" />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60);
    });
    view.rerender(<PreviewPane backend={backend} item={item(2)} home="/home/u" />);
    await settle();
    expect(preview).toHaveBeenCalledTimes(1);
    expect(preview.mock.calls[0]![0]).toMatchObject({ fileId: 2 });
  });

  it("never shows an answer for an older selection, even when it comes last", async () => {
    const { backend, asked } = fakeBackend();
    const view = render(<PreviewPane backend={backend} item={item(1, "first.md")} home="/home/u" />);
    await settle();
    view.rerender(<PreviewPane backend={backend} item={item(2, "second.md")} home="/home/u" />);
    await settle();
    expect(asked).toHaveLength(2);
    await act(async () => {
      asked[1]!.resolve(preview(text("second body"), { file_id: 2, name: "second.md" }));
    });
    expect(screen.getByText("second body")).toBeTruthy();
    await act(async () => {
      asked[0]!.resolve(preview(text("first body"), { file_id: 1, name: "first.md" }));
    });
    expect(screen.queryByText("first body")).toBeNull();
    expect(screen.getByText("second body")).toBeTruthy();
  });

  it("shows no preview of the old selection while the new one is loading", async () => {
    const { backend, asked } = fakeBackend();
    const view = render(<PreviewPane backend={backend} item={item(1)} home="/home/u" />);
    await settle();
    await act(async () => {
      asked[0]!.resolve(preview(text("old body")));
    });
    expect(screen.getByText("old body")).toBeTruthy();
    view.rerender(<PreviewPane backend={backend} item={item(2)} home="/home/u" />);
    expect(screen.queryByText("old body")).toBeNull();
    expect(screen.getByText("Loading preview\u2026")).toBeTruthy();
  });

  it("shows the sentence the engine gives when a preview cannot be made", async () => {
    const { backend, asked } = fakeBackend();
    render(<PreviewPane backend={backend} item={item(1)} home="/home/u" />);
    await settle();
    await act(async () => {
      asked[0]!.reject("The search engine is not running.");
    });
    expect(screen.getByText("The search engine is not running.")).toBeTruthy();
  });

  it("asks nothing for an app, and says what to select", async () => {
    const { backend, preview } = fakeBackend();
    render(<PreviewPane backend={backend} item={{ key: "app:x", kind: "app" } as Item} home={null} />);
    await settle();
    expect(preview).not.toHaveBeenCalled();
    expect(screen.getByText("Select a file or a photo to see it here.")).toBeTruthy();
  });

  it("asks for the page of a PDF match and shows its text without line numbers", async () => {
    const { backend, asked, preview: askFor } = fakeBackend();
    render(
      <PreviewPane
        backend={backend}
        item={item(1, "report.pdf", { reason: "contents", kind: "pdf", page: 2, line: null })}
        home="/home/u"
      />,
    );
    await settle();
    expect(askFor.mock.calls[0]?.[0]).toMatchObject({ page: 2, line: null });
    await act(async () => {
      asked[0]!.resolve(preview(text("Page two\nsecond line\n"), { kind: "pdf" }));
    });
    expect(document.querySelectorAll(".preview-line")).toHaveLength(2);
    expect(document.querySelector(".preview-line-no")).toBeNull();
    expect(document.querySelector(".preview-line-match")).toBeNull();
  });

  it("shows text as text, numbered, with the matching line marked and tabs kept", async () => {
    const { backend, asked } = fakeBackend();
    render(<PreviewPane backend={backend} item={item(1, "n1.md", { reason: "contents", line: 4 })} home="/home/u" />);
    await settle();
    await act(async () => {
      asked[0]!.resolve(
        preview(text("one\n\tindented\r\n<b>three</b>\u0007\nfour\n", 3, true)),
      );
    });
    const rows = Array.from(document.querySelectorAll(".preview-line"));
    expect(rows.map((r) => r.querySelector(".preview-line-no")?.textContent)).toEqual(["3", "4", "5", "6"]);
    const marked = document.querySelectorAll(".preview-line-match");
    expect(marked).toHaveLength(1);
    expect(marked[0]!.querySelector(".preview-line-no")?.textContent).toBe("4");
    expect(rows[1]!.querySelector(".preview-line-text")?.textContent).toBe("\tindented");
    expect(rows[2]!.querySelector(".preview-line-text")?.textContent).toBe("<b>three</b>\ufffd");
    expect(document.querySelector(".preview-code b")).toBeNull();
    expect(screen.getByText("Showing the first part.")).toBeTruthy();
  });

  it("gives the reason when there is nothing to show", async () => {
    const { backend, asked } = fakeBackend();
    render(<PreviewPane backend={backend} item={item(1)} home="/home/u" />);
    await settle();
    await act(async () => {
      asked[0]!.resolve(preview({ type: "none", reason: "The contents of this file are not read." }));
    });
    expect(screen.getByText("The contents of this file are not read.")).toBeTruthy();
    expect(document.querySelector("img")).toBeNull();
  });

  it("says at the top that a missing file is gone, and shows the last saved copy below", async () => {
    const { backend, asked } = fakeBackend();
    render(<PreviewPane backend={backend} item={item(1)} home="/home/u" />);
    await settle();
    await act(async () => {
      asked[0]!.resolve(preview(text("saved words"), { exists: false }));
    });
    const banner = screen.getByText("This file is no longer on disk.");
    expect(banner.getAttribute("role")).toBe("status");
    const copy = screen.getByText("saved words");
    expect(screen.getByText("Last saved copy.")).toBeTruthy();
    // The banner is at the top: before the stored text.
    expect(banner.compareDocumentPosition(copy) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("shows a photo fitted, with its dimensions, size and date", async () => {
    const { backend, asked } = fakeBackend();
    render(<PreviewPane backend={backend} item={item(3, "cat.jpg", {}, true)} home="/home/u" />);
    await settle();
    await act(async () => {
      asked[0]!.resolve(
        preview(
          { type: "image", jpeg: "AAEC", width: 1200, height: 800 },
          { name: "cat.jpg", path: "/home/u/notes/cat.jpg", kind: "jpg" },
        ),
      );
    });
    const img = document.querySelector("img.preview-picture") as HTMLImageElement;
    expect(img.getAttribute("src")).toBe("data:image/jpeg;base64,AAEC");
    expect(screen.getByText("1200 \u00d7 800 px")).toBeTruthy();
    expect(screen.getByText("2.4 MB")).toBeTruthy();
    expect(screen.getByText("19 Dec 2026")).toBeTruthy();
  });

  it("writes the name in full and shortens the folder in the middle", async () => {
    const { backend, asked } = fakeBackend();
    const long = `${"quarterly-report-".repeat(12)}final.pdf`;
    const deep = `/home/u/${"very-long-folder-name/".repeat(10)}end`;
    render(
      <PreviewPane
        backend={backend}
        item={fileItem(wire(1, long, { path: `${deep}/${long}` }), "file")}
        home="/home/u"
      />,
    );
    await settle();
    await act(async () => {
      asked[0]!.resolve(preview(text("x"), { name: long, path: `${deep}/${long}` }));
    });
    expect(screen.getByText(long)).toBeTruthy();
    const folder = document.querySelector(".preview-folder")!;
    expect(folder.textContent!.length).toBeLessThanOrEqual(48);
    expect(folder.textContent).toContain("\u2026");
    expect(folder.textContent!.startsWith("~/")).toBe(true);
  });

  it("is quiet when no row is selected", () => {
    const { backend, preview: ask } = fakeBackend();
    render(<PreviewPane backend={backend} item={null} home={null} />);
    expect(screen.getByText("Select a file or a photo to see it here.")).toBeTruthy();
    expect(ask).not.toHaveBeenCalled();
  });
});

describe("how a picture was found, in the preview", () => {
  const picture = (id: number, extra: Partial<WireFile>) =>
    fileItem({ id, path: `/home/u/pics/p${id}.png`, name: `p${id}.png`, kind: "image", reason: "name", ...extra }, "file");

  it("says nothing new for a text file", () => {
    const { backend } = fakeBackend();
    const { container } = render(
      <PreviewPane backend={backend} item={item(1, "n1.md", { reason: "contents", snippet_parts: [{ text: "hello" }] })} home="/home/u" />,
    );
    expect(container.querySelector(".preview-found")).toBeNull();
    expect(container.querySelector(".preview-snippet")).toBeNull();
    expect(screen.queryByText("Text in picture")).toBeNull();
  });

  it("gives a picture found by its text both reasons and the snippet with its marked words", () => {
    const { backend } = fakeBackend();
    const { container } = render(
      <PreviewPane
        backend={backend}
        item={picture(2, { reason: "contents", also: ["looks_like"], snippet_parts: [{ text: "the " }, { text: "gate", hit: true }] })}
        home="/home/u"
      />,
    );
    expect(screen.getByText("Text in picture, looks like it")).toBeTruthy();
    expect(container.querySelector(".preview-snippet")?.textContent).toContain("gate");
  });

  it("gives a picture that only looks like the query no words, as its row", () => {
    const { backend } = fakeBackend();
    const { container } = render(<PreviewPane backend={backend} item={picture(3, { reason: "looks_like" })} home="/home/u" />);
    expect(container.querySelector(".preview-found")).toBeNull();
    expect(container.querySelector(".preview-snippet")).toBeNull();
  });

  it("gives a picture found by its name and its look the words of its row", () => {
    const { backend } = fakeBackend();
    render(<PreviewPane backend={backend} item={picture(4, { reason: "name", also: ["looks_like"] })} home="/home/u" />);
    expect(screen.getByText("Looks like it")).toBeTruthy();
  });
});
