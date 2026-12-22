import { describe, expect, it } from "vitest";
import { clean, cleanParts, extensionMark, folderLabel, plainText, reasonLabel, shortenMiddle } from "./format";

describe("clean", () => {
  it("shows control characters and bidi overrides as a replacement character", () => {
    expect(clean("a\u0007b")).toBe("a\ufffdb");
    expect(clean("x\u202eexe.txt")).toBe("x\ufffdexe.txt");
    expect(clean("\u2066a\u2069")).toBe("\ufffda\ufffd");
    expect(clean("a\u202a\u202b\u202c\u202d\u202eb")).toBe("a\ufffd\ufffd\ufffd\ufffd\ufffdb");
    expect(clean("tab\there")).toBe("tab\ufffdhere");
  });
  it("turns line breaks in snippets into spaces", () => {
    expect(clean("a\nb\tc", true)).toBe("a b c");
    expect(clean("a\u0000b", true)).toBe("a\ufffdb");
  });
  it("leaves markup alone: it is only text", () => {
    expect(clean("<img src=x onerror=1>")).toBe("<img src=x onerror=1>");
  });
  it("joins neighbouring parts of the same kind and drops empty ones", () => {
    expect(cleanParts([{ text: "a" }, { text: "" }, { text: "b" }, { text: "c", hit: true }])).toEqual([
      { text: "ab", hit: false },
      { text: "c", hit: true },
    ]);
  });
});

describe("shortenMiddle", () => {
  const plain = (text: string) => [{ text, hit: false }];
  it("leaves short names alone", () => {
    expect(plainText(shortenMiddle(plain("a.txt"), 20))).toBe("a.txt");
  });
  it("keeps the start and the extension", () => {
    const out = plainText(shortenMiddle(plain("a".repeat(100) + ".pdf"), 30));
    expect(Array.from(out).length).toBe(30);
    expect(out.endsWith(".pdf")).toBe(true);
    expect(out.startsWith("aaaa")).toBe(true);
    expect(out).toContain("\u2026");
  });
  it("keeps what was a hit", () => {
    const parts = [
      { text: "report", hit: true },
      { text: "-".repeat(80) + "final.docx", hit: false },
    ];
    const out = shortenMiddle(parts, 30);
    expect(out[0]).toEqual({ text: "report", hit: true });
    expect(plainText(out).endsWith(".docx")).toBe(true);
  });
  it("counts letters outside the basic plane once", () => {
    const out = shortenMiddle(plain("\u{1F600}".repeat(50) + ".md"), 20);
    expect(Array.from(plainText(out)).length).toBe(20);
  });
});

describe("folderLabel", () => {
  it("writes the home folder as a tilde", () => {
    expect(folderLabel("/home/u/docs/a.txt", "/home/u")).toBe("~/docs");
    expect(folderLabel("/home/u/a.txt", "/home/u/")).toBe("~");
    expect(folderLabel("/home/user2/a.txt", "/home/user")).toBe("/home/user2");
  });
  it("handles the root and windows paths", () => {
    expect(folderLabel("/a.txt", null)).toBe("/");
    expect(folderLabel("C:\\Users\\u\\a.txt", "C:\\Users\\u")).toBe("~");
  });
  it("cuts a long folder at the start", () => {
    const out = folderLabel("/" + "very-long-folder/".repeat(10) + "a.txt", null, 40);
    expect(out.startsWith("\u2026")).toBe(true);
    expect(Array.from(out).length).toBeLessThanOrEqual(40);
  });
});

describe("labels", () => {
  it("names the quiet reasons and nothing for plain name matches", () => {
    expect(reasonLabel("contents")).toBe("Contents");
    expect(reasonLabel("similar_name")).toBe("Similar name");
    expect(reasonLabel("spelling")).toBe("Spelling");
    expect(reasonLabel("name")).toBeNull();
    expect(reasonLabel("looks_like")).toBeNull();
    expect(reasonLabel("meaning")).toBe("Similar meaning");
    // A newer engine may send reasons this page does not know.
    expect(reasonLabel("unknown")).toBeNull();
    expect(reasonLabel("from_the_future")).toBeNull();
  });
  it("marks files by extension", () => {
    expect(extensionMark("a.markdown")).toBe("MAR");
    expect(extensionMark("Makefile")).toBe("");
    expect(extensionMark(".bashrc")).toBe("");
  });
});
