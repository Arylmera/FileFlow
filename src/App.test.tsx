import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, test } from "vitest";
import App from "./App";
import { answer, callsOf, card, config, folder, later, send } from "./test/backend";

const open = (name: string) => fireEvent.click(screen.getByRole("button", { name }));

/** The app with two rules, on the Flow page. */
async function start(p = config({ card: [card()], folder: [folder()] })) {
  answer("get_config", p);
  render(<App />);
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
});

test("a finished drive asks before it erases, and Escape keeps the files", async () => {
  await start();
  await send("drive-pending", { uuid: "CARD-1", label: "Sony", files: 2, ask_erase: true, ask_eject: false });
  expect(screen.getByRole("dialog", { name: "Sony is imported" })).toBeTruthy();
  fireEvent.keyDown(window, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(callsOf("finish_drive")).toEqual([{ uuid: "CARD-1", erase: false, eject: false }]);
});
