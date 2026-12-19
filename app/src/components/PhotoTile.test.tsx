import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { thumbnailUrl } from "../backend";
import { fileItem, type FileItem, type WireFile } from "../results";
import { PhotoTile } from "./PhotoTile";

/**
 * An IntersectionObserver the test drives: `see` says which elements are in view now and
 * calls the observers that watch them.
 */
class FakeObserver {
  static all: FakeObserver[] = [];
  watching: Element[] = [];
  constructor(readonly callback: IntersectionObserverCallback) {
    FakeObserver.all.push(this);
  }
  observe(el: Element) {
    this.watching.push(el);
  }
  disconnect() {
    this.watching = [];
  }
  unobserve() {}
  takeRecords() {
    return [];
  }
  get root() {
    return null;
  }
  get rootMargin() {
    return "";
  }
  get thresholds() {
    return [];
  }
}

function see(visible: Element[]) {
  act(() => {
    for (const observer of FakeObserver.all) {
      const entries = observer.watching
        .filter((el) => visible.includes(el))
        .map((target) => ({ target, isIntersecting: true }) as unknown as IntersectionObserverEntry);
      if (entries.length > 0) observer.callback(entries, observer as unknown as IntersectionObserver);
    }
  });
}

vi.stubGlobal("IntersectionObserver", FakeObserver);

afterEach(() => {
  cleanup();
  FakeObserver.all = [];
});

const photo = (id: number, name = `photo-${id}.jpg`): FileItem =>
  fileItem(
    { id, path: `/home/u/pics/${name}`, name, kind: "jpg", reason: "looks_like" } as WireFile,
    "photo",
  );

function grid(items: FileItem[]) {
  return (
    <div className="grid">
      {items.map((item) => (
        <PhotoTile
          key={item.key}
          item={item}
          id={`opt-${item.id}`}
          selected={false}
          onSelect={() => {}}
          onActivate={() => {}}
          onMenu={() => {}}
        />
      ))}
    </div>
  );
}

describe("photo tiles", () => {
  it("does not give any of 200 photos a picture until it is near the view", () => {
    const items = Array.from({ length: 200 }, (_, i) => photo(i + 1));
    const { container } = render(grid(items));
    expect(container.querySelectorAll("img")).toHaveLength(0);
    const tiles = Array.from(container.querySelectorAll(".tile"));
    // The first screen: about a dozen tiles.
    see(tiles.slice(0, 12).map((tile) => tile.querySelector(".tile-picture")!));
    const loaded = Array.from(container.querySelectorAll("img"));
    expect(loaded).toHaveLength(12);
    expect(loaded[0]!.getAttribute("src")).toBe(thumbnailUrl(1, "/home/u/pics/photo-1.jpg"));
    // Scrolling down brings the next ones in, and the first stay loaded.
    see(tiles.slice(100, 112).map((tile) => tile.querySelector(".tile-picture")!));
    expect(container.querySelectorAll("img")).toHaveLength(24);
  });

  it("loads a picture as it comes near, once, and not again", () => {
    const { container } = render(grid([photo(1)]));
    const picture = container.querySelector(".tile-picture")!;
    see([picture]);
    see([picture]);
    expect(container.querySelectorAll("img")).toHaveLength(1);
  });

  it("shows the name in the picture's place when the picture cannot be shown", () => {
    const { container } = render(grid([photo(1, "lost.jpg")]));
    see([container.querySelector(".tile-picture")!]);
    fireEvent.error(container.querySelector("img")!);
    expect(container.querySelector(".tile-placeholder")!.textContent).toBe("lost.jpg");
    expect(container.querySelector(".tile-name")!.textContent).toBe("");
    expect(container.querySelector("img")).toBeNull();
  });

  it("shows the name on one line, shortened in the middle, and the whole name in the label", () => {
    const name = `${"holiday-pictures-".repeat(6)}beach.jpg`;
    const { container, getByRole } = render(grid([photo(1, name)]));
    const shown = container.querySelector(".tile-name")!.textContent!;
    expect(shown.length).toBeLessThanOrEqual(36);
    expect(shown).toContain("\u2026");
    expect(shown.endsWith("beach.jpg")).toBe(true);
    expect(getByRole("option").getAttribute("aria-label")).toBe(name);
  });

  it("keeps the selection on the tile, whatever the picture", () => {
    const { container } = render(
      <div className="grid">
        <PhotoTile item={photo(1)} id="a" selected onSelect={() => {}} onActivate={() => {}} onMenu={() => {}} />
      </div>,
    );
    expect(container.querySelector(".tile")!.getAttribute("data-selected")).toBe("true");
  });

  it("asks a Windows webview for the http address of the thumbnail scheme", () => {
    const agent = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Windows NT 10.0)");
    try {
      expect(thumbnailUrl(7, "/p/a.jpg")).toBe("http://thumb.localhost/7?path=%2Fp%2Fa.jpg");
    } finally {
      agent.mockRestore();
    }
  });

  it("encodes a path with spaces, quotes, unicode and percent signs as a query value", () => {
    const url = thumbnailUrl(42, "/home/u/a b/\"q\" caf\u00e9 100%.jpg");
    expect(url).toBe("thumb://localhost/42?path=%2Fhome%2Fu%2Fa%20b%2F%22q%22%20caf%C3%A9%20100%25.jpg");
  });
});
