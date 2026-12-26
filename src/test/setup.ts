// Runs before each test file: a simulated Tauri bridge, and the browser parts jsdom lacks.
import "./bridge";
import { cleanup } from "@testing-library/react";
import { afterEach, beforeEach } from "vitest";
import { resetBackend } from "./backend";

window.matchMedia ??= ((query: string) => ({
  matches: false,
  media: query,
  addEventListener() {},
  removeEventListener() {},
})) as unknown as typeof window.matchMedia;

beforeEach(resetBackend);
afterEach(cleanup);
