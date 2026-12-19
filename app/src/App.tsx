import { useEffect, useRef } from "react";
import type { Backend } from "./backend";
import { Footer } from "./components/Footer";
import { Results } from "./components/Results";
import { SearchBox } from "./components/SearchBox";

interface Props {
  backend: Backend;
}

export function App({ backend }: Props) {
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    let stop: (() => void) | undefined;
    let cancelled = false;

    // The program must hear that the page is ready only after the page listens for the
    // show event. Otherwise the first show could be missed.
    void backend
      .onShown(() => {
        input.current?.focus();
        input.current?.select();
        // The frame after the next one is the first that holds the window as shown.
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            void backend.painted();
          });
        });
      })
      .then((unlisten) => {
        if (cancelled) {
          unlisten();
          return;
        }
        stop = unlisten;
        return backend.pageReady();
      });

    return () => {
      cancelled = true;
      stop?.();
    };
  }, [backend]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        void backend.hide();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [backend]);

  return (
    <main className="panel">
      <SearchBox inputRef={input} />
      <Results />
      <Footer />
    </main>
  );
}
