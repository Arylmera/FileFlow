// The dialog shell: backdrop, dialog role, Escape, and focus that stays inside. Written by
// hand because <dialog> and `inert` are too new for the oldest macOS WebKit we support.
import { useEffect, useLayoutEffect, useRef, type ReactNode } from "react";

const FOCUSABLE = "button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled)";

export function Modal({
  titleId,
  onClose,
  children,
}: {
  titleId: string;
  onClose: () => void;
  children: ReactNode;
}) {
  const box = useRef<HTMLDivElement>(null);

  // Give the focus back on close. Read during the first render, before autoFocus moves it;
  // a layout effect, so it runs before a dialog that follows this one takes the focus.
  const opener = useRef(document.activeElement as HTMLElement | null);
  useLayoutEffect(() => () => opener.current?.focus(), []);

  // A dialog can open on its own (a drive finished): take the focus from the control behind
  // it, or the next Enter would press that. A child with autoFocus already has it.
  useEffect(() => {
    if (!box.current!.contains(document.activeElement)) box.current!.focus();
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
      if (e.key !== "Tab") return;
      // Every step is ours: macOS WebKit skips buttons on its own Tab, and so leaves the dialog.
      e.preventDefault();
      const items = [...box.current!.querySelectorAll<HTMLElement>(FOCUSABLE)];
      const at = items.indexOf(document.activeElement as HTMLElement);
      const next = e.shiftKey ? (at <= 0 ? items.length - 1 : at - 1) : (at + 1) % items.length;
      items[next]?.focus();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  // Text selected in a field with the mouse let go outside is a click on the backdrop, too.
  const pressed = useRef(false);

  return (
    <div
      className="modal-backdrop"
      onMouseDown={(e) => (pressed.current = e.target === e.currentTarget)}
      onClick={(e) => pressed.current && e.target === e.currentTarget && onClose()}
    >
      <div
        ref={box}
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
      >
        {children}
      </div>
    </div>
  );
}
