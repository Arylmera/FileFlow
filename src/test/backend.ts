// The Rust side as the tests see it: answers per command, a log of the calls, and events.
import { emit } from "@tauri-apps/api/event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act } from "@testing-library/react";
import { emptyConfig, newCard, newFolder, type CardRule, type Config, type FolderRule } from "../api";

type Args = Record<string, unknown>;
type Answer = (args: Args) => unknown;

/** Every call since the test began, in order. */
export let calls: { cmd: string; args: Args }[] = [];
let answers: Record<string, Answer> = {};

/** What the app said in a message box. */
export const alerts = () => callsOf("plugin:dialog|message").map((a) => a.message);

/** The calls of one command. */
export const callsOf = (cmd: string) => calls.filter((c) => c.cmd === cmd).map((c) => c.args);

/** Answer a command from now on. A function gets the arguments and may return a promise. */
export function answer(cmd: string, value: unknown) {
  answers[cmd] = typeof value === "function" ? (value as Answer) : () => value;
}

export function resetBackend() {
  calls = [];
  answers = {
    get_config: () => emptyConfig,
    get_platform: () => "windows",
    get_activity: () => [],
    get_runs: () => [],
    get_stats: () => [],
    get_paused: () => false,
    undo_keys: () => [],
    folder_watch_status: () => [],
    list_mounted_cards: () => [],
    dest_writable: () => true,
    "plugin:autostart|is_enabled": () => false,
    "plugin:app|version": () => "0.0.0",
  };
  mockIPC(
    (cmd, payload) => {
      const args = (payload ?? {}) as Args;
      calls.push({ cmd, args });
      return answers[cmd]?.(args) ?? null;
    },
    { shouldMockEvents: true },
  );
}

/** The user's answer to the next questions: the first button, or Cancel. */
export const answerQuestions = (yes: boolean) =>
  answer("plugin:dialog|message", (a: Args) => {
    const labels = (a.buttons as { OkCancelCustom: [string, string] } | undefined)?.OkCancelCustom;
    return labels?.[yes ? 0 : 1];
  });

/** Send an event as the Rust side does, and let React draw the result. */
export const send = (event: string, payload: unknown) => act(() => emit(event, payload));

export const card = (p: Partial<CardRule> = {}): CardRule => ({
  ...newCard(),
  uuid: "CARD-1",
  label: "Sony",
  dest: "/out",
  ...p,
});
export const folder = (p: Partial<FolderRule> = {}): FolderRule => ({
  ...newFolder(),
  label: "Sorter",
  id: "/in",
  watch: "/in",
  dest: "/out",
  ...p,
});
export const config = (p: Partial<Config> = {}): Config => ({ ...emptyConfig, ...p });

/** A promise that the test settles when it wants. */
export function later<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((a, b) => ((resolve = a), (reject = b)));
  return { promise, resolve, reject };
}
