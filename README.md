<p align="center">
  <img src="docs/assets/banner.svg" alt="FileFlow — automatic file ingest & routing for macOS" width="100%">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows-000000?logo=apple&logoColor=white" alt="Platform: macOS | Windows">
  <a href="https://tauri.app"><img src="https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white" alt="Tauri 2"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-1.77+-DEA584?logo=rust&logoColor=white" alt="Rust 1.77+"></a>
  <a href="https://react.dev"><img src="https://img.shields.io/badge/React-19-61DAFB?logo=react&logoColor=black" alt="React 19"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-3B6FE0" alt="License: MIT"></a>
</p>

<p align="center">
  A quiet menu-bar / tray app that moves your files where they belong — automatically, and safely.<br>
  Ingest a <b>drive into dated folders</b>, route <b>one folder into another</b>, or import straight <b>into Apple Photos</b>.<br>
  Native on <b>macOS</b>, and on <b>Windows</b> via an MSI installer (Photos import is macOS-only).
</p>

<p align="center">
  <a href="#what-it-does">What it does</a> ·
  <a href="#safety-model">Safety</a> ·
  <a href="#install">Install</a> ·
  <a href="#first-run-setup">Setup</a> ·
  <a href="#configure">Configure</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="#files--locations">Files</a>
</p>

---

## What it does

FileFlow watches **sources** and routes new files to **destinations** — verified on the way,
safe by default. Three flows, set up once from the control panel and then left alone:

| | Flow | What happens |
|---|---|---|
| 💾 | **Drive → folder** | Plug in a recognised external drive (SD card, USB stick, …) and FileFlow copies its files into a destination, organized by capture date, verifies every copy, then — optionally — wipes and ejects the drive. Moves any file type by default; filter by extension if you want. |
| 📁 | **Folder → folder** | Watch a folder; whatever lands in it is moved into a target folder, filtered by extension. |
| 🖼️ | **Folder → Photos** | Point a watched folder (e.g. your Lightroom exports) at an Apple Photos album, and new files are imported automatically. *(macOS only.)* |

A destination is **any writable path** — a local folder, a cloud-synced folder (OneDrive,
iCloud Drive, Dropbox, Google Drive), a mounted network share (SMB/NFS, e.g. a TrueNAS
dataset), or another drive — plus Apple Photos as a built-in destination.

The goal is a tool you trust to run unattended and rarely need to open.

## Safety model

Your files are irreplaceable, so the destructive path — wiping a drive after ingest — is deliberately paranoid:

- **Verified copies** — every copy is compared byte for byte against a second read of the source before it counts, so a corrupted write or a flaky card read is caught. The copy gets its real name last: after a power cut, one that was cut off is a `.fileflow-part-…` file. Delete it only when you still have the original or a finished copy.
- **All-or-nothing deletion** — the drive is wiped *only* after *every* file in the set has copied and verified — at the destination *and* the backup destination, if one is set. Any single failure — including the destination going unreachable mid-run — aborts deletion entirely, so a partial or interrupted copy can never lose data.
- **Space checked first** — an import that won't fit at its destination doesn't start.
- **Never overwrites** — a different file with the same name gets a `-1`, `-2`… suffix; byte-identical files already at the destination are skipped, so running it again is safe.
- **Photos has the last word** — after an import into Apple Photos, only a file that Photos confirms is archived or deleted; a duplicate or a doubtful one stays in the watched folder. A file that Photos left out as a duplicate, or that the rule leaves in place, is offered to Photos once; it is offered again when the file changes or when you change what the rule does with its files.
- **Safe moves** — folder moves to another disk or a network share are copied, verified, and only then removed from the source; the last move of each folder rule can be undone.

## Install

### Windows (MSI)

Grab the latest `FileFlow_x.y.z_x64_en-US.msi` from the
[releases page](https://github.com/Arylmera/FileFlow/releases) and run it. The installer
takes care of everything, including fetching the WebView2 runtime on machines that don't
have it yet. The build is unsigned, so SmartScreen may warn on first run — click
**More info ▸ Run anyway**. Upgrades install over the previous version (same MSI upgrade
code), keeping your config.

On Windows, FileFlow lives in the **system tray**; the *Drive → folder* and
*Folder → folder* flows work exactly as on macOS. *Folder → Photos* is macOS-only.

### macOS

FileFlow is a personal utility, not an App Store download. The fastest way in — one command, nothing else to do:

```sh
curl -fsSL https://raw.githubusercontent.com/Arylmera/FileFlow/main/install.sh | sh
```

This grabs the latest release, drops `FileFlow.app` into `/Applications`, and launches it. macOS only quarantines files a *browser* downloads, so an app delivered over `curl` carries no quarantine flag — the unsigned build opens straight away, with **no Gatekeeper prompt and no right-click ▸ Open**. (Reading a script before piping it to a shell is always fair — it's [`install.sh`](install.sh).)

Prefer to do it by hand? Drag `FileFlow.app` into `/Applications` and launch it. A browser-downloaded build *is* quarantined, so macOS warns on first run — right-click the app ▸ **Open**, or clear the flag once with `xattr -dr com.apple.quarantine /Applications/FileFlow.app`. Building it yourself? See [Build from source](#build-from-source).

On first launch FileFlow lives in the **menu bar** (no Dock icon by default). Click the tray icon to open the control panel.

## First-run setup

On Windows no special permissions are needed — install and go.

On macOS, depending on which flows you use, FileFlow needs one or two permissions. It detects when either is missing and surfaces guidance in the window — you don't have to hunt for them blind.

| Permission | Why it's needed | Where to grant it |
|---|---|---|
| **Full Disk Access** | Read drive contents under `/Volumes` and write into protected destinations (e.g. `~/Library/CloudStorage`). | *System Settings ▸ Privacy & Security ▸ Full Disk Access* |
| **Automation (Photos)** | Control Photos to import into an album — only for a *Folder → Photos* rule. macOS prompts on the first import. | *System Settings ▸ Privacy & Security ▸ Automation* |

> [!NOTE]
> Ad-hoc dev builds re-prompt for these on every rebuild, because the signature changes each time. To make grants stick, sign with a stable identity — see [Code signing & TCC persistence](#code-signing--tcc-persistence).

## Configure

Open the control panel from the tray icon, then add the rules you need:

1. **Drive rule** (drive → folder) — pick a drive to recognise and its destination; choose whether to verify-then-wipe-and-eject after a successful copy, and optionally restrict it to certain extensions.
2. **Folder rule** (folder → folder, or folder → Photos) — point a watched folder at a target folder or an Apple Photos album, filtered by extension.
3. Leave it running. Trigger a run manually any time, and check the **activity log** for what happened.

Dates come from the photo's EXIF capture time when it has one (JPEG, HEIF, and TIFF-based RAWs such as ARW, NEF, DNG, CR2), else from the file's modification time. Folder and filename templates take `{year}`, `{date}`, `{name}`, `{camera}`, and for filenames also `{time}`, `{orig}` and `{seq}`.

Also in the panel: a backup destination per drive, RAW+JPEG pair handling, subfolder watching, run hours and battery pause, notification level, monthly stats (*Flow ▸ Stats*), and exporting or importing your rules (*Settings*).

Settings live in a single config file, managed entirely from the UI — see [Files & locations](#files--locations).

## Build from source

**Prerequisites:** Rust ≥ 1.77, Node ≥ 18 (the interface tests need Node ≥ 22.22). On macOS: Xcode Command Line Tools; on
Windows: the MSVC build tools (the Tauri bundler downloads WiX itself for the MSI).

```sh
npm install
npm run tauri dev             # run with hot-reload
cargo test -p fileflow-core   # run the domain-logic tests
npm test                      # run the interface tests
```

Produce a release build:

```sh
npm run tauri build      # macOS → target/release/bundle/macos/FileFlow.app
npm run build:dmg        # also build the installer .dmg (GUI session only — see below)
npm run build:msi        # Windows → target/release/bundle/msi/FileFlow_x.y.z_x64_en-US.msi
```

The default build produces the `.app` only, which works headlessly. The **`.dmg`** step
drives Finder via AppleScript to lay out the disk-image window and only succeeds in an
interactive GUI login session — run `npm run build:dmg` from a logged-in desktop, or just
distribute the `.app`.

### Publishing a release

The `curl | sh` installer pulls the latest GitHub release's `FileFlow.app.tar.gz`. To cut one:

```sh
npm run tauri build                                       # → target/release/bundle/macos/FileFlow.app
APP=target/release/bundle/macos/FileFlow.app
codesign --force --deep -s - "$APP"                       # re-seal ad-hoc — the bundler can leave it unsealed
codesign --verify --deep --strict "$APP"                  # must pass, or the app launches as "damaged"
tar -czf FileFlow.app.tar.gz -C "$(dirname "$APP")" FileFlow.app
shasum -a 256 FileFlow.app.tar.gz > FileFlow.app.tar.gz.sha256   # installer verifies this
gh release create v0.1.0 FileFlow.app.tar.gz FileFlow.app.tar.gz.sha256
```

The re-seal matters: an unsealed bundle (no `Contents/_CodeSignature`) fails Gatekeeper's
integrity check and is killed on launch even via `curl`. Re-signing keeps it **ad-hoc** —
no Developer ID, no notarization — just *valid*. For later versions, bump the tag
(`gh release create v0.1.1 …`).

### Code signing & TCC persistence

The default build is **ad-hoc signed**, so its signature changes on every rebuild and
macOS re-prompts for the permissions above each time. To make grants persist across
rebuilds, sign with a stable identity (Apple Development or Developer ID) — list yours with
`security find-identity -v -p codesigning`:

```sh
export APPLE_SIGNING_IDENTITY="Apple Development: you@example.com (TEAMID)"
npm run tauri build
```

(or set `bundle.macOS.signingIdentity` in `src-tauri/tauri.conf.json`). The bundle
identifier `com.guillaumelemer.fileflow` is fixed, which TCC also keys on. The
hardened-runtime entitlement needed to control Photos lives in
[`src-tauri/entitlements.plist`](src-tauri/entitlements.plist)
(`com.apple.security.automation.apple-events`) and is applied automatically when signing;
it's inert for ad-hoc dev builds.

## Files & locations

| | macOS | Windows |
|---|---|---|
| **Config** | `~/Library/Application Support/com.guillaumelemer.fileflow/config.toml` | `%APPDATA%\com.guillaumelemer.fileflow\config.toml` |
| **Logs** | `~/Library/Logs/com.guillaumelemer.fileflow/fileflow.log` | `%LOCALAPPDATA%\com.guillaumelemer.fileflow\logs\fileflow.log` |

`runs.jsonl` (run history, behind *Flow ▸ History* and *Stats*) and `undo.json` (the last move per folder rule) sit beside the config, with `photos.json` (the files that a Photos rule dealt with and left in place).
Each folder rule has an `id` that joins it to its history; an older file gets its ids at the first start, after FileFlow copied it to `config.before-ids-1.toml`.
If the config, `undo.json` or `photos.json` is damaged, FileFlow says so at the start and keeps a copy of it (`config.damaged-1.toml`) before it writes a new one.

Both are managed from the UI — *Settings ▸ Open config folder* / *Open log file*;
verbosity via *Settings ▸ Log level*.

By default the app runs as a menu-bar agent (no Dock icon) on macOS, and from the system
tray on Windows. On macOS, *Settings* toggles the Dock and menu-bar icons independently —
at least one stays visible so the window is always reachable. It launches at login when
enabled and enforces a single instance.

## Architecture

Rust + Tauri 2 + React/TypeScript. Domain logic lives in a pure, Tauri-free `core` crate
(unit-tested); `src-tauri` is the shell, `src` the UI.

```
core/        pure domain logic (config, ingest, photos) — `cargo test -p fileflow-core`
src-tauri/   Tauri shell: watchers (what starts a run), flows (what a run does), commands, tray, state
src/         React control panel
```

## License

[MIT](LICENSE) © 2026 Lemer Guillaume
