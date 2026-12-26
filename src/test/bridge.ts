// api.ts looks for the Tauri bridge once, while it loads: it must exist before that.
Object.assign(window, { __TAURI_INTERNALS__: {} });
