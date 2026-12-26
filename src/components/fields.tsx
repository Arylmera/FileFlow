// Shared form primitives used by every rule editor and the settings page.
import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import * as api from "../api";
import { csvToList, linesToList, listToCsv, listToLines, pickFolder } from "../lib/util";

/**
 * Labelled field with an example placeholder and a one-line "how to fill it" hint. A screen
 * reader gets the label as the name, and the hint and the badge as the description.
 */
export function Field({
  label,
  help,
  error = false,
  badge,
  children,
}: {
  label: string;
  help?: string;
  error?: boolean; // the help text is an error message
  badge?: ReactNode;
  children: ReactNode;
}) {
  const id = useId();
  const box = useRef<HTMLDivElement>(null);
  // The control is somewhere in `children` (often beside a button), so it is joined here.
  useLayoutEffect(() => {
    const control = box.current!.querySelector("input, select, textarea");
    control?.setAttribute("id", id);
    control?.setAttribute("aria-describedby", `${id}-badge ${id}-help`);
  });
  return (
    <div className="field" ref={box}>
      <span className="lbl">
        <label htmlFor={id}>{label}</label>
        {badge != null && <span id={`${id}-badge`}> {badge}</span>}
      </span>
      {children}
      {help != null && (
        <span id={`${id}-help`} className={error ? "help err" : "help"}>
          {help}
        </span>
      )}
    </div>
  );
}

export function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="group">
      <div className="group-title">{title}</div>
      {children}
    </div>
  );
}

/**
 * List editor in one text field: comma-separated, or one entry per line with `lines`. Keeps
 * the raw typed text in local state so a trailing comma, space or new line survives —
 * normalizing on every keystroke would strip the separator and make it impossible to start
 * a new entry.
 */
export function ListField({
  label,
  help,
  value,
  onChange,
  placeholder,
  lines = false,
}: {
  label: string;
  help?: string;
  value: string[];
  onChange: (v: string[]) => void;
  placeholder?: string;
  lines?: boolean;
}) {
  const toList = lines ? linesToList : csvToList;
  const toText = lines ? listToLines : listToCsv;
  const [text, setText] = useState(() => toText(value));
  // Re-seed when the external value diverges from what's typed — e.g. a list row is
  // removed and React reuses this instance under an index key. Compared by content so an
  // in-progress trailing comma/space (which parses to the same list) isn't clobbered.
  const joined = value.join("\n");
  useEffect(() => {
    if (toList(text).join("\n") !== joined) setText(toText(value));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [joined]);
  const input = {
    placeholder,
    value: text,
    onChange: (e: { target: { value: string } }) => {
      setText(e.target.value);
      onChange(toList(e.target.value));
    },
  };
  return (
    <Field label={label} help={help}>
      {lines ? <textarea rows={2} {...input} /> : <input {...input} />}
    </Field>
  );
}

/** Rust's inline flags, `(?i)` and `(?i:…)`: valid at save time, unknown to JavaScript. */
const withoutFlags = (pattern: string) =>
  pattern.replace(/\(\?[a-zA-Z-]+\)/g, "").replace(/\(\?[a-zA-Z-]+:/g, "(?:");

/**
 * Single-pattern regex editor with an inline validity check. The authoritative
 * validation is server-side (save_config uses Rust's regex engine, which differs
 * slightly from JS); this just gives instant feedback on obvious typos.
 */
export function RegexField({
  label,
  help,
  placeholder,
  value,
  onChange,
}: {
  label: string;
  help?: string;
  placeholder?: string;
  value: string;
  onChange: (v: string) => void;
}) {
  let err: string | null = null;
  if (value) {
    try {
      new RegExp(withoutFlags(value));
    } catch (e) {
      err = (e as Error).message;
    }
  }
  // Patterns run in Rust's regex engine, which rejects lookarounds/backreferences —
  // say so up front rather than letting a save fail mysteriously.
  const dialect = "Rust regex syntax — lookarounds and backreferences aren't supported.";
  return (
    <Field
      label={label}
      help={err ?? (help ? `${help} ${dialect}` : dialect)}
      error={err !== null}
      badge={err ? <span className="badge warn">invalid</span> : undefined}
    >
      <input placeholder={placeholder} value={value} onChange={(e) => onChange(e.target.value)} />
    </Field>
  );
}

/** Destination-path field with a picker button and a live reachability badge. */
export function DestField({
  value,
  onChange,
  help,
  label = "Destination",
  placeholder = "~/Pictures/Imports",
}: {
  value: string;
  onChange: (v: string) => void;
  help?: string;
  label?: string;
  placeholder?: string;
}) {
  const [writable, setWritable] = useState<boolean | null>(null);
  useEffect(() => {
    if (!value) {
      setWritable(null);
      return;
    }
    let live = true;
    setWritable(null);
    // Each check writes a probe file, so wait until the typing stops.
    const timer = setTimeout(() => api.destWritable(value).then((w) => live && setWritable(w)), 300);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [value]);

  const badge =
    value &&
    (writable === null ? (
      <span className="badge">checking…</span>
    ) : writable ? (
      <span className="badge ok">reachable</span>
    ) : (
      <span className="badge warn">unreachable</span>
    ));

  return (
    <Field
      label={label}
      badge={badge}
      help={
        help ??
        "Where photos are copied — a folder on this computer, a cloud folder (OneDrive, iCloud…), a network share, or an external drive."
      }
    >
      <div className="row">
        <input
          placeholder={placeholder}
          value={value}
          onChange={(e) => onChange(e.target.value)}
        />
        <button
          onClick={async () => {
            const dir = await pickFolder();
            if (dir) onChange(dir);
          }}
        >
          Choose…
        </button>
      </div>
    </Field>
  );
}
