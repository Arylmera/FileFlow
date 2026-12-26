// The dialog shell: backdrop, dialog role, Escape, and focus that stays inside. Written by
// hand because <dialog> and `inert` are too new for the oldest macOS WebKit we support.
import { useEffect, useRef, type ReactNode } from "react";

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

  // A dialog can open on its own (a drive finished): take the focus from the control behind
  // it, or the next Enter would press that. A child with autoFocus already has it.
  useEffect(() => {
    if (!box.current!.contains(document.activeElement)) box.current!.focus();
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
      if (e.key !== "Tab") return;
      const items = [...box.current!.querySelectorAll<HTMLElement>(FOCUSABLE)];
      const at = items.indexOf(document.activeElement as HTMLElement);
      const leaves = e.shiftKey ? at <= 0 : at === -1 || at === items.length - 1;
      if (leaves) {
        e.preventDefault();
        (e.shiftKey ? items[items.length - 1] : items[0])?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        ref={box}
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        onClick={(e) => e.stopPropagation()}
      >
        {children}
      </div>
    </div>
  );
}
