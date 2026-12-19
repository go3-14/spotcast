import { describe, expect, it } from "vitest";
import { expandPath, folderStateWords } from "./folders";

describe("folderStateWords", () => {
  it("says each engine state in plain words", () => {
    expect(folderStateWords("ready")).toBe("Ready");
    expect(folderStateWords("unavailable")).toBe("Not reachable");
    expect(folderStateWords("emptied")).toBe("Looks empty");
    expect(folderStateWords("new")).toBe("Waiting to be read");
    expect(folderStateWords("other")).toBe("other");
  });
});

describe("expandPath", () => {
  it("takes ~ and ~/ as the home folder", () => {
    expect(expandPath("~/Documents", "/home/u")).toEqual({ path: "/home/u/Documents" });
    expect(expandPath("~/Documents/", "/home/u/")).toEqual({ path: "/home/u/Documents" });
    expect(expandPath("~", "/home/u")).toEqual({ path: "/home/u" });
  });

  it("takes absolute paths as they are, without a trailing slash", () => {
    expect(expandPath("  /data/notes/ ", "/home/u")).toEqual({ path: "/data/notes" });
    expect(expandPath("/", "/home/u")).toEqual({ path: "/" });
  });

  it("accepts Windows drive paths", () => {
    expect(expandPath("C:\\Users\\u\\Pictures", null)).toEqual({ path: "C:\\Users\\u\\Pictures" });
  });

  it("refuses a relative path, an empty one, and ~ without a home folder", () => {
    expect(expandPath("notes", "/home/u")).toEqual({
      error: "Start the path with / or ~/, for example ~/Documents.",
    });
    expect(expandPath("   ", "/home/u")).toEqual({ error: "Type a folder path first." });
    expect(expandPath("~/x", null)).toEqual({ error: "Type the full path, starting with /." });
  });
});
