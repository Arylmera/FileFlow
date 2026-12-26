// The shared "name this import" modal, driven by either flow (card or Photos).
import { useRef, useState } from "react";
import * as api from "../api";
import type { DateGroup, NameMode } from "../api";
import { Field } from "./fields";
import { Modal } from "./Modal";

// A request to name an import, from either flow — drives the shared naming modal.
export type NamingReq =
  | { kind: "card"; uuid: string; label: string; dates: DateGroup[] }
  | { kind: "photos"; index: number; label: string; dates: DateGroup[] };

export function NamingForm({
  req,
  mode,
  onClose,
}: {
  req: NamingReq;
  mode: NameMode;
  onClose: () => void;
}) {
  const [single, setSingle] = useState("");
  const [perDate, setPerDate] = useState<Record<string, string>>({});

  const [busy, setBusy] = useState(false);
  const sent = useRef(false); // a double click arrives before React draws the disabled button

  async function confirm() {
    if (sent.current) return;
    sent.current = true;
    setBusy(true);
    const names: Record<string, string> =
      mode === "single"
        ? Object.fromEntries(req.dates.map((d) => [d.date, single]))
        : perDate;
    try {
      if (req.kind === "card") await api.runIngestNow(req.uuid, names);
      else await api.runPhotosImportNow(req.index, names);
      onClose();
    } catch (e) {
      alert(String(e));
      sent.current = false;
      setBusy(false);
    }
  }

  const total = req.dates.reduce((n, d) => n + d.file_count, 0);
  const target = req.kind === "card" ? "destination folders" : "Photos albums";

  return (
    <Modal titleId="naming-title" onClose={onClose}>
      <h2 id="naming-title">Name this import</h2>
      <p className="subtitle">
        {req.label} · {total} files. These names become the {target}.
      </p>
      {mode === "single" ? (
        <Field label={`Name for all ${total} files`}>
          <input
            placeholder="e.g. Holiday"
            value={single}
            onChange={(e) => setSingle(e.target.value)}
            autoFocus
          />
        </Field>
      ) : (
        req.dates.map((d, i) => (
          <Field key={d.date} label={`${d.date} · ${d.file_count} files`}>
            <input
              placeholder="e.g. Holiday"
              value={perDate[d.date] ?? ""}
              autoFocus={i === 0}
              onChange={(e) => setPerDate((p) => ({ ...p, [d.date]: e.target.value }))}
            />
          </Field>
        ))
      )}
      <div className="row end">
        <button onClick={onClose}>Cancel</button>
        <button className="primary" disabled={busy} onClick={confirm}>
          Import {total} files
        </button>
      </div>
    </Modal>
  );
}
