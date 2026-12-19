import type { Ref } from "react";

interface Props {
  inputRef: Ref<HTMLInputElement>;
}

export function SearchBox({ inputRef }: Props) {
  return (
    <div className="search">
      <label className="visually-hidden" htmlFor="query">
        Search files, photos and apps
      </label>
      <input
        id="query"
        ref={inputRef}
        type="text"
        placeholder="Search files, photos and apps"
        autoComplete="off"
        autoCorrect="off"
        autoCapitalize="off"
        spellCheck={false}
        autoFocus
      />
    </div>
  );
}
