// The app shell: top bar with tabs and Save, the progress strip, live event
// subscriptions, and the shared naming modal. Each tab's content lives in views/.
import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import * as api from "./api";
import type { ActivityEntry, CardReady, Config, ConfigPatch, DrivePending, PhotosReady, Progress } from "./api";
import { DriveDoneForm } from "./components/DriveDoneForm";
import { NamingForm, type NamingReq } from "./components/NamingForm";
import { ActivityView } from "./views/ActivityView";
import { CardsView } from "./views/CardsView";
import { FlowView } from "./views/FlowView";
import { FoldersView } from "./views/FoldersView";
import { SettingsView } from "./views/SettingsView";
import { StatusView } from "./views/StatusView";
import { setLaunchAtLogin } from "./lib/util";
import "./App.css";

type Tab = "flow" | "status" | "cards" | "folders" | "activity" | "settings";

const TABS: Tab[] = ["flow", "status", "cards", "folders", "activity", "settings"];
const TAB_LABELS: Record<Tab, string> = {
  flow: "Flow",
  status: "Devices",
  cards: "External Drive",
  folders: "Folders",
  activity: "Activity",
  settings: "Settings",
};

let forms = 0;
/** A React key for a form, so that the next one never starts with the state of the last. */
const nextForm = () => ++forms;

export default function App() {
  const [tab, setTab] = useState<Tab>("flow");
  const [config, setConfig] = useState<Config>(api.emptyConfig);
  const [dirty, setDirty] = useState(false);
  const [activity, setActivity] = useState<ActivityEntry[]>([]);
  // Imports waiting for their names, shown one at a time.
  const [namings, setNamings] = useState<(NamingReq & { id: number })[]>([]);
  // Drives waiting on an "Ask first" erase/eject answer, shown one at a time.
  const [pendingDrives, setPendingDrives] = useState<(DrivePending & { id: number })[]>([]);
  const [progress, setProgress] = useState<Progress | null>(null);
  // The drive whose photo dates are being read.
  const [preparing, setPreparing] = useState<{ uuid: string; label: string } | null>(null);
  const preparingRef = useRef(false);
  const applyLaunch = useRef(false); // a loaded file waits for Save to set "Launch at login"
  const [platform, setPlatform] = useState("macos");

  useEffect(() => {
    api.getConfig().then(setConfig);
    api.getActivity(100).then(setActivity);
    api.getPlatform().then(setPlatform);

    const unlisten = [
      // Keep the bar while files remain; the final (total, total) event clears it.
      listen<Progress>("progress", (e) =>
        setProgress(e.payload.done >= e.payload.total ? null : e.payload),
      ),
      listen<ActivityEntry>("activity", (e) => setActivity((a) => [e.payload, ...a].slice(0, 200))),
      listen<CardReady>("card-ready", (e) =>
        askNames({ kind: "card", uuid: e.payload.uuid, label: e.payload.label, dates: e.payload.dates }),
      ),
      listen<PhotosReady>("photos-ready", (e) =>
        askNames({ kind: "photos", index: e.payload.index, label: "Import to Photos", dates: e.payload.dates }),
      ),
      listen<DrivePending>("drive-pending", (e) =>
        // A repeated question is a new object, and so a new form: the old one is answered.
        setPendingDrives((q) => [...q.filter((d) => d.uuid !== e.payload.uuid), { ...e.payload, id: nextForm() }]),
      ),
    ];
    return () => {
      unlisten.forEach((u) => u.then((f) => f()));
    };
  }, []);

  // A request waits for its turn. One more for the same source updates the dates of the first,
  // and its form keeps the names that are typed already.
  function askNames(req: NamingReq) {
    const source = (r: NamingReq) => (r.kind === "card" ? r.uuid.toLowerCase() : r.index);
    setNamings((all) => {
      const same = all.find((r) => source(r) === source(req));
      if (!same) return [...all, { ...req, id: nextForm() }];
      return all.map((r) => (r === same ? { ...req, id: same.id } : r));
    });
  }
  const naming = namings[0];

  // The rules as they are now, for code that waited.
  const current = useRef(config);
  current.current = config;

  async function save() {
    try {
      await api.saveConfig(config);
      // Only for a file that was loaded: the box itself acts at once, and the settings of a
      // new or damaged file are no choice.
      if (applyLaunch.current) {
        await setLaunchAtLogin(config.app.autostart)
          .then(() => (applyLaunch.current = false))
          .catch((e) => alert(`Saved, but "Launch at login" could not be changed: ${e}`));
      }
      if (current.current === config) setDirty(false); // else there are newer edits
    } catch (e) {
      // e.g. an invalid include/exclude regex rejected by save_config.
      alert(`Couldn't save: ${e}`);
    }
  }

  // "Import now" and "Run now" for a drive. Reading the dates for the names takes a while on
  // a full card and the window stays live, so one request runs at a time.
  async function importDrive(uuid: string, label: string, withNames: boolean) {
    if (dirty) {
      // The name question would follow the edits, and the import the saved rule.
      alert("Save your changes first.");
      return;
    }
    if (!withNames) return api.runIngestNow(uuid, {});
    if (preparingRef.current) return;
    preparingRef.current = true;
    setPreparing({ uuid, label });
    try {
      const dates = await api.prepareIngest(uuid);
      if (dates.length === 0) alert(`${label || "Drive"}: no files found to import.`);
      else askNames({ kind: "card", uuid, label, dates });
    } finally {
      preparingRef.current = false;
      setPreparing(null);
    }
  }

  const patchConfig = (patch: ConfigPatch) => {
    setConfig((c) => ({ ...c, ...(typeof patch === "function" ? patch(c) : patch) }));
    setDirty(true);
  };

  return (
    <div className="app">
      <header className="topbar">
        <strong>FileFlow</strong>
        <nav>
          {TABS.map((t) => (
            <button
              key={t}
              className={tab === t ? "tab active" : "tab"}
              aria-current={tab === t ? "page" : undefined}
              onClick={() => setTab(t)}
            >
              {TAB_LABELS[t]}
            </button>
          ))}
        </nav>
        <button className="save" disabled={!dirty} onClick={save}>
          {dirty ? "Save changes" : "✓ Saved"}
        </button>
      </header>

      {preparing !== null && (
        <div className="progress-strip" role="status">
          <span>{preparing.label || "Drive"}: reading the photo dates…</span>
          <progress aria-label="Reading the photo dates" />
        </div>
      )}

      {progress && (
        <div className="progress-strip">
          <span>
            {progress.label}: {progress.done}/{progress.total}
          </span>
          <progress aria-label={progress.label} value={progress.done} max={progress.total} />
        </div>
      )}

      <main>
        {tab === "flow" && (
          <FlowView
            config={config}
            dirty={dirty}
            onImportDrive={importDrive}
            onNavigate={setTab}
          />
        )}
        {tab === "status" && (
          <StatusView
            config={config}
            reading={preparing?.uuid.toLowerCase()}
            onImportDrive={importDrive}
          />
        )}
        {tab === "cards" && <CardsView config={config} patch={patchConfig} />}
        {tab === "folders" && (
          <FoldersView config={config} patch={patchConfig} isMac={platform === "macos"} dirty={dirty} />
        )}
        {tab === "activity" && <ActivityView activity={activity} />}
        {tab === "settings" && (
          <SettingsView
            config={config}
            patch={patchConfig}
            onLoad={(loaded) => {
              applyLaunch.current = true;
              patchConfig(loaded);
            }}
            isMac={platform === "macos"}
            dirty={dirty}
          />
        )}
      </main>

      {naming && (
        <NamingForm
          key={naming.id}
          req={naming}
          mode={
            naming.kind === "card"
              ? config.card.find((c) => c.uuid.toLowerCase() === naming.uuid.toLowerCase())
                  ?.name_mode ?? "per_date"
              : config.folder[naming.index]?.name_mode ?? "per_date"
          }
          onClose={() => setNamings((all) => all.filter((r) => r.id !== naming.id))}
        />
      )}

      {!naming && pendingDrives[0] && (
        <DriveDoneForm
          key={pendingDrives[0].id}
          req={pendingDrives[0]}
          onClose={() => setPendingDrives((q) => q.filter((d) => d.id !== pendingDrives[0].id))}
        />
      )}
    </div>
  );
}
