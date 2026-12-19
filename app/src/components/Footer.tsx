interface Props {
  /** The main keys for the selected item. */
  hints: string;
  /** A short message that takes the place of the keys, such as "Path copied". */
  notice?: string | null;
}

export function Footer({ hints, notice }: Props) {
  return (
    <footer className="footer">
      <span className="footer-text" aria-live="polite">
        {notice ?? hints}
      </span>
    </footer>
  );
}
