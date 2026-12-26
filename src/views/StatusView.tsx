// Devices: watcher status, mounted volumes, and manual import/eject actions.
import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import * as api from "../api";
import type { Config, MountedCard } from "../api";

export function StatusView({
  config,
  reading,
  onImportDrive,
}: {
  config: Config;
  reading?: string; // lowercase ID of the drive whose dates are being read
  onImportDrive: (uuid: string, label: string, askNames: boolean) => Promise<void>;
}) {
  const [cards, setCards] = useState<MountedCard[] | null>(null); // null: not read yet
  const lastRefresh = useRef(0);
  const [paused, setPaused] = useState(false);

  const refresh = () => {
    // Two refreshes can answer out of order; only the last one counts.
    const id = ++lastRefresh.current;
    api.listMountedCards().then((c) => id === lastRefresh.current && setCards(c));
    api.getPaused().then(setPaused);
  };
  useEffect(() => {
    refresh();
    const unlisten = [
      listen<boolean>("paused-changed", (e) => setPaused(e.payload)),
      listen("drives-changed", refresh),
    ];
    return () => {
      unlisten.forEach((u) => u.then((f) => f()));
    };
  }, []);

  async function importNow(uuid: string) {
    const rule = config.card.find((c) => c.uuid.toLowerCase() === uuid.toLowerCase());
    try {
      await onImportDrive(uuid, rule?.label ?? "", rule?.prompt_name ?? false);
    } catch (e) {
      alert(String(e));
    }
  }

  async function ejectNow(path: string) {
    try {
      await api.ejectNow(path);
      refresh();
    } catch (e) {
      alert(String(e));
    }
  }

  return (
    <section>
      <header className="view-head">
        <div>
          <h2>Devices</h2>
          <p className="subtitle">
            Watchers run in the background. Connect a drive or drop a Lightroom export to start an import.
          </p>
        </div>
        <div className="row">
          <button onClick={refresh}>Refresh</button>
          <button
            onClick={async () => {
              await api.setPaused(!paused);
              setPaused(!paused);
            }}
          >
            {paused ? "Resume watchers" : "Pause watchers"}
          </button>
        </div>
      </header>

      <p className={paused ? "badge warn" : "badge ok"}>Watchers {paused ? "paused" : "active"}</p>

      <h3>Mounted volumes</h3>
      {cards === null && <p className="muted" role="status">Looking for drives…</p>}
      {cards?.length === 0 && (
        <div className="empty">
          <p>No volumes detected.</p>
          <p className="hint">Connect a drive, or add a rule under External Drive.</p>
        </div>
      )}
      <ul className="list">
        {cards?.map((c) => (
          <li key={c.path} className="row spread">
            <span>
              {c.label}{" "}
              {c.matched ? (
                <span className="badge ok">rule: {c.rule_label}</span>
              ) : (
                <span className="badge">{c.uuid ?? "no uuid"}</span>
              )}
            </span>
            <span className="row">
              {c.matched && c.uuid && <button onClick={() => importNow(c.uuid!)}>Import now</button>}
              {c.ejectable && (
                <button disabled={!!c.uuid && c.uuid.toLowerCase() === reading} onClick={() => ejectNow(c.path)}>
                  Eject
                </button>
              )}
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}
