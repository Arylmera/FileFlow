// Runs before each test file: a simulated Tauri bridge, and the browser parts jsdom lacks.
import "./bridge";
import { invoke } from "@tauri-apps/api/core";
import { cleanup } from "@testing-library/react";
import { afterEach, beforeEach } from "vitest";
import { resetBackend } from "./backend";

// What the dialog plugin puts on the page. Its confirm calls a command that does not exist.
window.alert = (message) => void invoke("plugin:dialog|message", { message: String(message) });
window.confirm = ((message?: string) => invoke("plugin:dialog|confirm", { message })) as unknown as typeof window.confirm;

window.matchMedia ??= ((query: string) => ({
  matches: false,
  media: query,
  addEventListener() {},
  removeEventListener() {},
})) as unknown as typeof window.matchMedia;

beforeEach(resetBackend);
afterEach(cleanup);
