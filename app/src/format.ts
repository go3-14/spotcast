// Turning what the engine sends into what is shown. All of it is pure, and all of it works on
// text: names and snippets come from files the user did not write, so they are never HTML.

export interface Part {
  text: string;
  hit: boolean;
}

// Control characters and the bidirectional overrides and isolates (U+202A..202E, U+2066..2069)
// can hide or reorder what a name says. They are shown as a visible replacement character.
// eslint-disable-next-line no-control-regex
const UNSAFE = /[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g;
// eslint-disable-next-line no-control-regex
const SPACING = /[\t\n\r\u000b\u000c]/g;
export const REPLACEMENT = "\ufffd";

/** Text that is safe to show. With `spacing`, tabs and line breaks become a space (snippets). */
export function clean(text: string, spacing = false): string {
  const base = spacing ? text.replace(SPACING, " ") : text;
  return base.replace(UNSAFE, REPLACEMENT);
}

// Text with its layout kept: tabs and line feeds stay, carriage returns become line feeds.
const BLOCK_UNSAFE = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g;

/** File contents for a preview: safe to show as text, with tabs and line breaks kept. */
export function cleanBlock(text: string): string {
  return text.replace(/\r\n?/g, "\n").replace(BLOCK_UNSAFE, REPLACEMENT);
}

export function cleanParts(parts: readonly { text: string; hit?: boolean }[], spacing = false): Part[] {
  const out: Part[] = [];
  for (const part of parts) {
    const text = clean(part.text, spacing);
    if (text === "") continue;
    const hit = part.hit === true;
    const last = out[out.length - 1];
    if (last && last.hit === hit) last.text += text;
    else out.push({ text, hit });
  }
  return out;
}

export function plainText(parts: readonly Part[]): string {
  return parts.map((part) => part.text).join("");
}

/**
 * Shortens text in the middle to at most `max` characters, keeping the start and the
 * extension, and keeps which parts were hits. Counts code points, not UTF-16 units.
 */
export function shortenMiddle(parts: readonly Part[], max: number): Part[] {
  const chars: { ch: string; hit: boolean }[] = [];
  for (const part of parts) {
    for (const ch of part.text) chars.push({ ch, hit: part.hit });
  }
  if (chars.length <= max || max < 8) return [...parts];
  const text = chars.map((c) => c.ch).join("");
  const dot = text.lastIndexOf(".");
  const extension = dot > 0 ? Array.from(text.slice(dot)) : [];
  // A long "extension" is not one.
  const tailLength = extension.length > 0 && extension.length <= 8 ? extension.length : 0;
  const tail = Math.max(tailLength + 3, Math.floor(max / 4));
  const head = max - tail - 1;
  const kept = [
    ...chars.slice(0, head),
    { ch: "\u2026", hit: false },
    ...chars.slice(chars.length - tail),
  ];
  const out: Part[] = [];
  for (const { ch, hit } of kept) {
    const last = out[out.length - 1];
    if (last && last.hit === hit) last.text += ch;
    else out.push({ text: ch, hit });
  }
  return out;
}

/** The folder of a path, with the home folder written as `~` and a long one cut at the start. */
export function folderLabel(path: string, home: string | null, max = 64): string {
  const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  let folder = cut > 0 ? path.slice(0, cut) : cut === 0 ? "/" : "";
  const base = home?.replace(/[\\/]+$/, "") ?? "";
  if (base !== "" && (folder === base || folder.startsWith(base + "/") || folder.startsWith(base + "\\"))) {
    folder = "~" + folder.slice(base.length);
  }
  const chars = Array.from(folder);
  if (chars.length <= max) return folder;
  const tail = chars.slice(chars.length - (max - 1)).join("");
  // Start at a whole folder name when there is one.
  const next = tail.search(/[\\/]/);
  return "\u2026" + (next > 0 && next < tail.length / 2 ? tail.slice(next) : tail);
}

/** The quiet label at the right of a row. Nothing for a plain name match. */
export function reasonLabel(reason: string): string | null {
  switch (reason) {
    case "contents":
      return "Contents";
    case "meaning":
      return "Similar meaning";
    case "similar_name":
      return "Similar name";
    case "spelling":
      return "Spelling";
    case "path":
      return "Path";
    default:
      return null;
  }
}

/**
 * The words for a picture: its usual label first (contents is "Text in picture" for a picture),
 * then "looks like it" when it also looks like the query. "Looks like it" has a capital when it
 * stands alone. Null when there is nothing to say, as for a plain name match or a photo that is
 * only a look.
 */
export function pictureLabel(reason: string, also: readonly string[], isPicture: boolean): string | null {
  if (!isPicture) return null;
  const words: string[] = [];
  const add = (word: string | null) => {
    if (word && !words.includes(word)) words.push(word);
  };
  // A picture found by its text says so only: "Similar meaning" is left out, to keep the label short
  // (`also` still has every reason).
  const byText = reason === "contents" || also.includes("contents");
  const usual = (way: string) => (way === "contents" ? "Text in picture" : reasonLabel(way));
  const shown = (way: string) => !(byText && way === "meaning");
  if (shown(reason)) add(usual(reason));
  for (const way of also) if (way !== "looks_like" && shown(way)) add(usual(way));
  if (also.includes("looks_like")) words.push(words.length > 0 ? "looks like it" : "Looks like it");
  return words.length > 0 ? words.join(", ") : null;
}

/** The file extension in capitals, at most three letters, for the mark. */
export function extensionMark(name: string): string {
  const dot = name.lastIndexOf(".");
  if (dot <= 0 || dot === name.length - 1) return "";
  return Array.from(name.slice(dot + 1).toUpperCase()).slice(0, 3).join("");
}
