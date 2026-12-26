import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { expect, test } from "vitest";
import type { Config } from "./api";
import App from "./App";
import { alerts, answer, answerQuestions, callsOf, card, config, folder, later, send } from "./test/backend";

const open = (name: string): void => void fireEvent.click(screen.getByRole("button", { name }));

/** The app with two rules, on the Flow page. */
async function start(p = config({ card: [card()], folder: [folder()] })) {
  answer("get_config", p);
  render(<App />);
  await screen.findByText("FileFlow");
  await waitFor(() => expect(screen.queryByText("No automations yet.")).toBeNull());
}

test("an edit is saved with all the rules", async () => {
  await start();
  open("Folders");
  const save = screen.getByRole<HTMLButtonElement>("button", { name: "✓ Saved" });
  expect(save.disabled).toBe(true);
  fireEvent.change(screen.getByDisplayValue("Sorter"), { target: { value: "Scans" } });
  open("Save changes");
  await waitFor(() => expect(save.textContent).toBe("✓ Saved"));
  const saved = callsOf("save_config").map((a) => a.config);
  expect(saved).toEqual([config({ card: [card()], folder: [folder({ label: "Scans" })] })]);
});

test("a drive asks for the names, and a late answer never replaces the open form", async () => {
  await start();
  const dates = later<unknown>();
  answer("prepare_ingest", () => dates.promise);
  answer("list_mounted_cards", [
    { label: "SD", path: "E:\\", uuid: "CARD-1", matched: true, rule_label: "Sony", ejectable: true },
  ]);
  open("Devices");
  fireEvent.click(await screen.findByRole("button", { name: "Import now" }));
  await send("photos-ready", { index: 0, dates: [{ date: "2026-06-20", year: "2026", file_count: 3 }] });
  fireEvent.change(screen.getByPlaceholderText("e.g. Holiday"), { target: { value: "Lake" } });
  dates.resolve([{ date: "2026-06-21", year: "2026", file_count: 1 }]);
  await waitFor(() => expect(screen.queryByText(/reading the photo dates/)).toBeNull());
  expect(screen.getByDisplayValue("Lake")).toBeTruthy();

  // The same source again: new dates, and the typed name stays. Then the drive has its turn.
  const more = [{ date: "2026-06-20", year: "2026", file_count: 3 }, { date: "2026-06-22", year: "2026", file_count: 2 }];
  await send("photos-ready", { index: 0, dates: more });
  expect(screen.getByDisplayValue("Lake")).toBeTruthy();
  open("Import 5 files");
  await waitFor(() => expect(callsOf("run_photos_import_now")).toEqual([{ index: 0, names: { "2026-06-20": "Lake" } }]));
  await screen.findByRole("button", { name: "Import 1 files" });
  expect(screen.getByPlaceholderText<HTMLInputElement>("e.g. Holiday").value).toBe("");
  open("Cancel");
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("a finished drive asks before it erases, and Escape keeps the files", async () => {
  await start();
  await send("drive-pending", { uuid: "CARD-1", label: "Sony", files: 2, ask_erase: true, ask_eject: false, problem: "" });
  expect(screen.getByRole("dialog", { name: "Sony is imported" })).toBeTruthy();
  fireEvent.keyDown(window, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(callsOf("finish_drive")).toEqual([{ uuid: "CARD-1", erase: false, eject: false }]);
});

test("undo asks first, and only a yes moves the files back", async () => {
  await start();
  answer("undo_keys", ["folder:/in"]);
  answer("undo_last", "undo: put back 1 file(s), 0 could not be");
  await send("run", {});
  fireEvent.click(await screen.findByRole("button", { name: /^Sorter:/ }));
  const undo = await screen.findByRole("button", { name: "Undo last move" });

  answerQuestions(false);
  fireEvent.click(undo);
  await waitFor(() => expect(callsOf("plugin:dialog|message")).toHaveLength(1));
  expect(callsOf("undo_last")).toEqual([]);

  answerQuestions(true);
  fireEvent.click(undo);
  await waitFor(() => expect(callsOf("undo_last")).toEqual([{ ruleKey: "folder:/in" }]));
});

test("importing rules asks before it replaces the current ones", async () => {
  await start();
  open("Settings");
  answer("plugin:dialog|open", "/backup.toml");
  answer("import_config", config({ folder: [folder({ label: "From the file" })] }));

  answerQuestions(false);
  open("Import rules…");
  await waitFor(() => expect(callsOf("plugin:dialog|message")).toHaveLength(1));
  expect(screen.getByRole<HTMLButtonElement>("button", { name: "✓ Saved" }).disabled).toBe(true);

  answerQuestions(true);
  open("Import rules…");
  await screen.findByRole("button", { name: "Save changes" });
  open("Folders");
  expect(screen.getByDisplayValue("From the file")).toBeTruthy();
});

test("every question goes through the dialog plugin's own confirm", () => {
  const sources = import.meta.glob<string>(["./**/*.tsx", "!./**/*.test.tsx"], {
    query: "?raw",
    import: "default",
    eager: true,
  });
  const asking = Object.entries(sources).filter(([, s]) => /(await|!|\() *(window\.)?confirm\(/.test(s));
  expect(asking.length).toBeGreaterThan(0);
  for (const [file, source] of asking) {
    expect(source, file).toMatch(/import \{[^}]*\bconfirm\b[^}]*\} from "@tauri-apps\/plugin-dialog"/);
  }
});

test("an answer that fails keeps the question open, and keeping the files always closes it", async () => {
  await start();
  await send("drive-pending", { uuid: "CARD-1", label: "Sony", files: 2, ask_erase: true, ask_eject: false, problem: "" });
  answer("finish_drive", () => Promise.reject("The drive is no longer connected"));
  open("Erase 2 files");
  await waitFor(() => expect(alerts()).toEqual(["The drive is no longer connected"]));
  await waitFor(() => open("Erase 2 files"));
  await waitFor(() => expect(callsOf("finish_drive")).toHaveLength(2));
  await waitFor(() => open("Keep files"));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

test("two rules on one folder have their own history and undo", async () => {
  const run = { ts: new Date().toISOString(), flow: "folder", rule_key: "folder:/in#2", ok: 5, status: "ok" };
  await start(config({ folder: [folder({ label: "First" }), folder({ id: "/in#2", label: "Second", dest: "/b" })] }));
  answer("get_runs", [run]);
  answer("undo_keys", ["folder:/in#2"]);
  await send("run", {});
  fireEvent.click(await screen.findByRole("button", { name: /^First:/ }));
  await screen.findByText(/nothing routed yet/);
  expect(screen.queryByRole("button", { name: "Undo last move" })).toBeNull();
  fireEvent.click(await screen.findByRole("button", { name: /^Second:/ }));
  await screen.findByText(/5 files moved/);
  expect(screen.getByRole("button", { name: "Undo last move" })).toBeTruthy();
});

test("a question that comes back is a fresh form with the reason", async () => {
  await start();
  const ask = { uuid: "CARD-1", label: "Sony", files: 2, ask_erase: true, ask_eject: false, problem: "" };
  await send("drive-pending", ask);
  // The new question can arrive before the answer to the first one is confirmed.
  answer("finish_drive", async () => {
    await new Promise((done) => setTimeout(done)); // the click is over: React allows no nested act()
    await send("drive-pending", { ...ask, files: 1, problem: "1 file(s) could not be erased" });
  });
  open("Erase 2 files");
  const again = await screen.findByRole<HTMLButtonElement>("button", { name: "Erase 1 file" });
  await waitFor(() => expect(again.disabled).toBe(false));
  expect(screen.getByRole("alert").textContent).toBe("1 file(s) could not be erased");
});

/** The drive rules with every rule open, as the last save got them after `edit`. */
async function savedAfter(edit: () => void | Promise<void>) {
  await edit();
  open("Save changes");
  await waitFor(() => expect(callsOf("save_config").length).toBeGreaterThan(0));
  return callsOf("save_config").slice(-1)[0].config as Config;
}

test("Enter starts a new line in the source folders", async () => {
  await start();
  open("External Drive");
  const field = screen.getByPlaceholderText<HTMLTextAreaElement>("DCIM/100MSDCF");
  const saved = await savedAfter(() => {
    fireEvent.change(field, { target: { value: "DCIM/A\n" } });
    expect(field.value).toBe("DCIM/A\n");
    fireEvent.change(field, { target: { value: "DCIM/A\nDCIM/B, C" } });
  });
  expect(saved.card[0].sources).toEqual(["DCIM/A", "DCIM/B, C"]);
});

test("a filter with (?i), as the help suggests, is not marked as invalid", async () => {
  await start();
  open("External Drive");
  const type = (value: string) => fireEvent.change(screen.getByPlaceholderText("^IMG_\\d+"), { target: { value } });
  for (const good of ["(?i)^img_\\d+", "^(?i:img)_", "a(?:b|c)"]) {
    type(good);
    expect(screen.queryByText("invalid"), good).toBeNull();
  }
  for (const bad of ["(?i)(", "[a"]) {
    type(bad);
    expect(screen.getByText("invalid"), bad).toBeTruthy();
  }
});

test("a new drive rule takes every file type, and an old rule keeps its own", async () => {
  await start(config({ card: [card({ extensions: ["arw"] })] }));
  open("External Drive");
  const saved = await savedAfter(() => open("+ Add drive"));
  expect(saved.card.map((c) => c.extensions)).toEqual([["arw"], []]);
});

test("a field is named by its label alone, with the help as its description", async () => {
  await start();
  open("External Drive");
  const field = screen.getByLabelText("Destination");
  await waitFor(() => {
    const described = field.getAttribute("aria-describedby")!.split(" ").map((id) => document.getElementById(id)?.textContent ?? "");
    expect(described[0].trim()).toBe("reachable");
    expect(described[1]).toMatch(/^Where photos are copied/);
  });
  fireEvent.change(field, { target: { value: "" } });
  expect(screen.getByLabelText("Destination")).toBe(field);
  // Every field on every page has a name.
  for (const page of ["External Drive", "Folders", "Settings"]) {
    open(page);
    for (const control of document.querySelectorAll<HTMLInputElement>(".field input, .field select, .field textarea")) {
      expect(control.labels?.length, control.outerHTML).toBe(1);
    }
  }
});

test("the destination of a route shows its state and can be picked", async () => {
  await start(config({ card: [card({ routes: [{ extensions: ["arw"], dest: "/raw", layout: "" }] })] }));
  answer("dest_writable", (a: { path: string }) => a.path !== "/raw");
  const picked = later<string>();
  answer("plugin:dialog|open", () => picked.promise);
  open("External Drive");
  const row = within(document.querySelector<HTMLElement>(".route-row")!);
  await row.findByText("unreachable");
  const saved = await savedAfter(async () => {
    fireEvent.click(row.getByRole("button", { name: "Choose…" }));
    // An edit while the picker is open is kept.
    fireEvent.change(row.getByLabelText("Folder structure"), { target: { value: "{year}" } });
    picked.resolve("/archive");
    await row.findByDisplayValue("/archive");
  });
  expect(saved.card[0].routes).toEqual([{ extensions: ["arw"], dest: "/archive", layout: "{year}" }]);
});

test("removing a rule leaves the others open or closed as they were", async () => {
  const rules = ["A", "B", "C"];
  const route = (x: string) => ({ extensions: [x], dest: "", layout: "" });
  await start(
    config({
      card: rules.map((label) => card({ uuid: label, label, routes: label === "C" ? rules.map(route) : [] })),
      folder: rules.map((label) => folder({ id: label, label })),
    }),
  );
  for (const page of ["External Drive", "Folders"]) {
    open(page);
    const rule = (label: string) => screen.getByText(label, { selector: "strong" }).closest("details")!;
    const third = rule("C");
    rule("B").open = true;
    fireEvent.click(within(rule("B")).getByRole("button", { name: "Remove" }));
    expect(rule("C")).toBe(third);
    expect([rule("A").open, rule("C").open]).toEqual([false, false]);
  }
  open("External Drive");
  const routes = () => [...document.querySelectorAll<HTMLElement>(".route-row")];
  const [first, second, last] = routes();
  fireEvent.click(within(second).getByRole("button", { name: "Remove route" }));
  expect(routes()).toEqual([first, last]);
});

test("a change made while the app waits for the system is kept", async () => {
  await start();
  open("Settings");
  const enabled = later<void>();
  answer("plugin:autostart|enable", () => enabled.promise);
  await waitFor(() => expect(screen.getByLabelText<HTMLInputElement>("Launch at login").disabled).toBe(false));
  answer("plugin:autostart|is_enabled", true);
  fireEvent.click(screen.getByLabelText("Launch at login"));
  fireEvent.click(screen.getByLabelText("Start minimized"));
  enabled.resolve();
  await waitFor(() => expect(screen.getByLabelText<HTMLInputElement>("Launch at login").checked).toBe(true));

  open("Folders");
  const picked = later<string>();
  answer("plugin:dialog|open", () => picked.promise);
  const saved = await savedAfter(async () => {
    fireEvent.click(screen.getAllByRole("button", { name: "Choose…" })[0]);
    fireEvent.change(screen.getByDisplayValue("Sorter"), { target: { value: "Scans" } });
    picked.resolve("/picked");
    await screen.findByDisplayValue("/picked");
  });
  expect(saved.app).toMatchObject({ autostart: true, start_minimized: true });
  expect(saved.folder[0]).toMatchObject({ label: "Scans", watch: "/picked" });
});

const oneDate = [{ date: "2026-06-20", year: "2026", file_count: 3 }];

test("a double click starts one import, and after an error it can be tried again", async () => {
  await start();
  await send("card-ready", { uuid: "CARD-1", label: "Sony", volume_root: "", dates: oneDate });
  const refused = later<void>();
  answer("run_ingest_now", () => refused.promise.then(() => Promise.reject("the drive is busy")));
  const button = screen.getByRole<HTMLButtonElement>("button", { name: "Import 3 files" });
  act(() => {
    button.click();
    button.click();
  });
  expect(button.disabled).toBe(true);
  refused.resolve();
  await waitFor(() => expect(button.disabled).toBe(false));
  expect(callsOf("run_ingest_now")).toHaveLength(1);
  answer("run_ingest_now", null);
  fireEvent.click(button);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(callsOf("run_ingest_now")).toHaveLength(2);
});

const mounted = { label: "SD", path: "E:\\", uuid: "CARD-1", matched: true, rule_label: "Sony", ejectable: true };

test("an empty drive says so and opens no form", async () => {
  await start();
  answer("list_mounted_cards", [mounted]);
  answer("prepare_ingest", []);
  open("Devices");
  fireEvent.click(await screen.findByRole("button", { name: "Import now" }));
  await waitFor(() => expect(alerts()).toEqual(["Sony: no files found to import."]));
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("a drive is not imported with rules that are not saved", async () => {
  await start();
  answer("list_mounted_cards", [mounted]);
  open("External Drive");
  fireEvent.click(screen.getByLabelText("Ask me for a name before importing"));
  open("Devices");
  fireEvent.click(await screen.findByRole("button", { name: "Import now" }));
  await waitFor(() => expect(alerts()).toEqual(["Save your changes first."]));
  expect([...callsOf("run_ingest_now"), ...callsOf("prepare_ingest")]).toEqual([]);
});

test("a dialog closes only on a click that began outside it", async () => {
  await start();
  await send("card-ready", { uuid: "CARD-1", label: "Sony", volume_root: "", dates: oneDate });
  const outside = document.querySelector(".modal-backdrop")!;
  // Selecting text and letting go outside: the browser then clicks the backdrop.
  fireEvent.mouseDown(screen.getByPlaceholderText("e.g. Holiday"));
  fireEvent.mouseUp(outside);
  fireEvent.click(outside);
  expect(screen.queryByRole("dialog")).not.toBeNull();
  fireEvent.mouseDown(outside);
  fireEvent.mouseUp(screen.getByRole("dialog"));
  fireEvent.click(screen.getByRole("dialog"));
  expect(screen.queryByRole("dialog")).not.toBeNull();
  fireEvent.mouseDown(outside);
  fireEvent.click(outside);
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("a drive that is connected shows on the open Devices page", async () => {
  await start();
  open("Devices");
  await screen.findByText("No volumes detected.");
  answer("list_mounted_cards", [mounted]);
  await send("drives-changed", null);
  await screen.findByRole("button", { name: "Import now" });
});

test("a drive can't be ejected while its dates are read", async () => {
  await start();
  answer("list_mounted_cards", [mounted, { ...mounted, uuid: "OTHER", path: "F:\\", matched: false }]);
  const dates = later<unknown>();
  answer("prepare_ingest", () => dates.promise);
  open("Devices");
  fireEvent.click(await screen.findByRole("button", { name: "Import now" }));
  const locked = () => screen.getAllByRole<HTMLButtonElement>("button", { name: "Eject" }).map((b) => b.disabled);
  expect(locked()).toEqual([true, false]);
  dates.resolve(oneDate);
  await waitFor(() => expect(locked()).toEqual([false, false]));
});

test("an edit made during a save is not marked as saved", async () => {
  await start();
  open("Folders");
  fireEvent.change(screen.getByDisplayValue("Sorter"), { target: { value: "Scans" } });
  const saving = later<void>();
  answer("save_config", () => saving.promise);
  open("Save changes");
  fireEvent.change(screen.getByDisplayValue("Scans"), { target: { value: "Scans 2" } });
  await act(async () => saving.resolve());
  open("Save changes");
  await waitFor(() => screen.getByRole("button", { name: "✓ Saved" }));
  expect(callsOf("save_config").map((a) => (a.config as Config).folder[0].label)).toEqual(["Scans", "Scans 2"]);
});

test("the launch setting of a loaded file is applied on Save, and an error is shown", async () => {
  await start();
  let on = true;
  answer("plugin:autostart|is_enabled", () => on);
  answer("plugin:autostart|disable", () => Promise.reject("access denied"));
  answer("plugin:dialog|open", "/rules.toml");
  answer("import_config", config({ folder: [folder({ label: "Loaded" })], app: { ...config().app, autostart: false } }));
  answerQuestions(true);
  open("Settings");
  const box = () => screen.getByLabelText<HTMLInputElement>("Launch at login");
  await waitFor(() => expect(box().checked).toBe(true));
  fireEvent.click(screen.getByRole("button", { name: /^Import/ }));
  await waitFor(() => screen.getByRole("button", { name: "Save changes" }));
  expect(callsOf("plugin:autostart|disable")).toHaveLength(0); // not before Save

  open("Save changes");
  await waitFor(() => expect(alerts().slice(-1)[0]).toMatch(/^Saved, but .*access denied$/));
  // The next save tries again.
  answer("plugin:autostart|disable", () => void (on = false));
  fireEvent.click(screen.getByLabelText("Start minimized"));
  open("Save changes");
  await waitFor(() => expect(box().checked).toBe(false));
  // And one with nothing new leaves the system alone.
  const before = callsOf("plugin:autostart|is_enabled").length;
  open("Folders");
  fireEvent.change(screen.getByDisplayValue("Loaded"), { target: { value: "Loaded 2" } });
  open("Save changes");
  await waitFor(() => screen.getByRole("button", { name: "✓ Saved" }));
  expect(callsOf("plugin:autostart|is_enabled")).toHaveLength(before);
});

test("a loaded file turns the launch setting on, also when the saved rules said so already", async () => {
  await start();
  answer("plugin:dialog|open", "/rules.toml");
  answer("import_config", config());
  answerQuestions(true);
  open("Settings");
  fireEvent.click(screen.getByRole("button", { name: /^Import/ }));
  await waitFor(() => open("Save changes"));
  await waitFor(() => expect(callsOf("plugin:autostart|enable")).toHaveLength(1));
});

test("a launch setting that can't be changed says so", async () => {
  await start();
  answer("plugin:autostart|enable", () => Promise.reject("access denied"));
  open("Settings");
  const box = screen.getByLabelText<HTMLInputElement>("Launch at login");
  await waitFor(() => expect(box.disabled).toBe(false));
  fireEvent.click(box);
  await waitFor(() => expect(alerts()).toEqual(['"Launch at login" could not be changed: access denied']));
  expect(box.checked).toBe(false);
  screen.getByRole("button", { name: "✓ Saved" });
});

const css = Object.values(import.meta.glob("./App.css", { query: "?raw", import: "default", eager: true }))[0] as string;

test("no control is drawn out of the order that the Tab key follows", () => {
  expect(css).not.toMatch(/[\s;{]order:|-reverse/);
});

test("the actions of a rule are not hidden until the mouse is over them", () => {
  expect(css).toMatch(/\.lane-actions \{/);
  expect(css).not.toMatch(/(:hover|:focus-within) \.lane-actions/);
  expect(css.match(/\.lane-actions \{[^}]*/)![0]).not.toMatch(/opacity|visibility|pointer-events|absolute/);
});

test("a folder that is gone shows, also when the app finds out while the page opens", async () => {
  const status = later<boolean[]>();
  answer("folder_watch_status", () => status.promise);
  await start();
  open("Folders");
  await waitFor(() => expect(callsOf("folder_watch_status")).toHaveLength(1));
  await send("watch-status", [false]);
  await act(async () => status.resolve([])); // the answer from before the app had looked
  expect(screen.getByText(/not watched/)).toBeTruthy();
});
