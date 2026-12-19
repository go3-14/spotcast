import { useRef, type Ref } from "react";
import { LIST_ID } from "./Results";

interface Props {
  inputRef: Ref<HTMLInputElement>;
  onQuery: (value: string) => void;
  /** The id of the selected option, for screen readers. */
  activeId: string | undefined;
  expanded: boolean;
  onComposing: (composing: boolean) => void;
}

export function SearchBox({ inputRef, onQuery, activeId, expanded, onComposing }: Props) {
  const composing = useRef(false);
  return (
    <div className="search">
      <label className="visually-hidden" htmlFor="query">
        Search files, photos and apps
      </label>
      <input
        id="query"
        ref={inputRef}
        type="text"
        role="combobox"
        aria-expanded={expanded}
        aria-controls={LIST_ID}
        aria-autocomplete="list"
        aria-activedescendant={activeId}
        placeholder="Search files, photos and apps"
        autoComplete="off"
        autoCorrect="off"
        autoCapitalize="off"
        spellCheck={false}
        autoFocus
        onChange={(e) => {
          if (composing.current || (e.nativeEvent as InputEvent).isComposing) return;
          onQuery(e.target.value);
        }}
        onCompositionStart={() => {
          composing.current = true;
          onComposing(true);
        }}
        onCompositionEnd={(e) => {
          composing.current = false;
          onComposing(false);
          onQuery(e.currentTarget.value);
        }}
      />
    </div>
  );
}
