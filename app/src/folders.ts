// Folder rules the page shows: what a state means in plain words, and how a typed path
// becomes an absolute one. The engine has the final say on every path it is given.

/** A folder state from the engine, in words for the list. */
export function folderStateWords(state: string): string {
  switch (state) {
    case "ready":
      return "Ready";
    case "unavailable":
      return "Not reachable";
    case "emptied":
      return "Looks empty";
    case "new":
      return "Waiting to be read";
    default:
      return state;
  }
}

/**
 * A typed folder path, as an absolute path. `~` and `~/…` use the home folder. Anything else
 * must already be absolute (starting with `/`, or a Windows drive).
 */
export function expandPath(input: string, home: string | null): { path: string } | { error: string } {
  const typed = input.trim();
  if (typed === "") return { error: "Type a folder path first." };
  if (typed === "~" || typed.startsWith("~/") || typed.startsWith("~\\")) {
    if (!home) return { error: "Type the full path, starting with /." };
    const base = home.replace(/[\\/]+$/, "");
    const rest = typed.slice(1).replace(/[\\/]+$/, "");
    return { path: base + rest };
  }
  if (typed.startsWith("/") || /^[A-Za-z]:[\\/]/.test(typed)) {
    return { path: typed.length > 1 ? typed.replace(/[\\/]+$/, "") : typed };
  }
  return { error: "Start the path with / or ~/, for example ~/Documents." };
}
