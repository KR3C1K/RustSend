# RustSend — LocalSend GUI written in Rust

RustSend is a standalone Rust GUI built on top of the [LocalSend](https://github.com/localsend/localsend) core crate (protocol v2). This project reuses the LocalSend protocol implementation and assets; it is not affiliated with the LocalSend project.
It is intentionally outside the Cargo workspace: run all commands from this
directory and set `CARGO_TARGET_DIR` to keep build output outside the repo.

## Build & run

```bash
cd support/prototypes/rust_gui
CARGO_TARGET_DIR=/tmp/rustsend-target cargo build
CARGO_TARGET_DIR=/tmp/rustsend-target cargo run
```

On KDE Plasma Wayland the app uses Wayland natively. No extra system packages
are needed for the GUI itself; the folder/file dialogs use the XDG desktop
portal.

## What is implemented

- HTTPS LocalSend v2 server + TLS identity and multicast discovery, started
  automatically; stopped on exit.
- Persistent identity (`identity.pem`) so the fingerprint is stable across
  restarts.
- Settings persisted in `settings.json`: device name, save folder, Quick Save,
  PIN flag, auto finish, history, language (English/Polski/System), theme and
  minimize-to-tray behaviour.
- Sidebar layout (Receive / Send / Settings) with vector icons for File,
  Folder, Text and Paste.
- Sending text messages and files/folders (prepare-upload + upload).
- Receiving with Accept/Decline or automatic Quick Save, saving to the chosen
  folder.
- Favorites (heart) on discovered devices.
- Native system tray via `ksni` (StatusNotifierItem), using a square icon
  inspired by the original LocalSend logo; the icon color is configurable.
  "Minimize to tray" controls whether closing the window hides it to the tray
  or quits the application.
- Optional receive PIN, receive history and web upload mode.

## Configuration

Files live in `$XDG_CONFIG_HOME/localsend-rust-gui/` (or
`~/.config/rustsend/`).
