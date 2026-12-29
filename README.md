# iNotch

A MacBook-style notch for Windows 11, written in Rust with [Slint](https://slint.dev).

iNotch sits at the top centre of your main screen. It stays out of the way until you need it, shows live
activity (music, timers, notifications, charging) while closed, and opens into a row of small panels.
It is light: around 7 MB of private memory and close to 0 % CPU while idle, with no GPU context, no
WebView and no telemetry.

## Features

| Panel | What it does |
|---|---|
| **Overview** | Clock (digital or analog), date, battery, weather, Up Next and Now Playing at a glance |
| **Control Center** | macOS-style modules: Wi-Fi, Bluetooth, airplane mode, dark mode, brightness, volume, now playing, output device, Mixer, Screenshot, Lock and Sleep |
| **Mixer** | Per-app volume and mute |
| **Music** | Any Windows media session (Spotify, browsers…): artwork, seek, previous / play-pause / next |
| **Notifications** | Windows notifications as a banner in the closed notch, plus a list |
| **Notes** | Up to 5 quick notes |
| **To-dos** | A simple checklist |
| **Clipboard** | History of copied text, images and files, encrypted on disk, kept 48 h unless pinned |
| **Shelf** | Drop files on the notch to park them, drag them out again later |
| **Timer & Alarms** | Countdown timers and daily or one-off alarms |
| **Ask** | Chat with an AI model through OpenRouter, OpenAI, Anthropic or any OpenAI-compatible server (bring your own key) |
| **Weather** | Current conditions, hourly and 7-day forecast |
| **Hardware** | CPU, RAM, GPU, network and ping |

Panels can be reordered or hidden in Settings. The notch comes in dark or light, colour or black & white,
with ten accent colours.

Settings is a macOS-style window with a sidebar and search, light or dark with Windows. With auto-hide, **Hide
while music plays** keeps the closed notch off screen during music; move the cursor to the top edge to see it.

## Install

Download `iNotch-Setup-<version>.exe` from the [latest release](https://github.com/rocrubio/iNotch/releases/latest)
and run it. It installs for your account only: no admin rights, files go to `%LOCALAPPDATA%\Programs\iNotch`, with a
Start menu entry and, if you switch it on, a desktop shortcut. Running a newer setup updates iNotch in place; a
running iNotch is asked to quit first.

The installer is not code-signed yet, so Windows SmartScreen may warn: choose **More info › Run anyway**. Each release
also has a `.sha256` file. To check your download, compare it with the output of:

```powershell
Get-FileHash .\iNotch-Setup-<version>.exe -Algorithm SHA256
```

To uninstall, use **Settings › Apps › Installed apps › iNotch**. Your data is kept unless you switch on **Also delete
my iNotch data**, which removes `%APPDATA%\iNotch`, `%TEMP%\iNotch` and the API keys iNotch stored in Credential Manager.
For scripts, `/VERYSILENT` installs or uninstalls without a window and never deletes data.

Requires Windows 10 1809 or later (designed for Windows 11), x64.

<a href="https://slint.dev"><img alt="Made with Slint" src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" width="160"></a>

## Usage

- **Open:** move the cursor to the top centre of the main screen, or press `Ctrl+Alt+Space`.
- **Pin:** the pin button keeps the panel open when the cursor leaves. `Esc` closes it.
- **Settings and Quit:** the buttons at the right of the panel row, or right-click the tray icon.

A short setup runs on first launch. Everything it asks can be changed later in Settings.

## Privacy

- All data stays on your PC in `%APPDATA%\iNotch\`.
- Clipboard history and a saved Ask chat are encrypted with Windows DPAPI (bound to your Windows account).
- AI API keys are stored in Windows Credential Manager, never in plain files.
- One exception to the encryption: if you put copied files from the history back on the clipboard and the originals
  have changed or are gone, iNotch writes its kept copies **unencrypted** to `%TEMP%\iNotch` so that they can be pasted.
  They stay there until iNotch next starts, which deletes that folder.
- iNotch only talks to [Open-Meteo](https://open-meteo.com) (weather, city search, ping) and, when you use Ask,
  the AI provider you picked. There is no telemetry and no auto-update check.

Uninstalling keeps your data unless you ask it to delete it too.

## Build from source

Requirements: [Rust](https://rustup.rs) (stable, MSVC toolchain), Visual Studio Build Tools with the
"Desktop development with C++" workload, and the Windows 11 SDK.

```powershell
cargo build --release
.\target\release\inotch.exe
```

Run the tests with `cargo test`.

### Installer

Also needs Python 3 and [Inno Setup](https://jrsoftware.org/isinfo.php) 6.7 or later.

```powershell
winget install JRSoftware.InnoSetup
.\installer\build.ps1
```

This builds `dist\iNotch-Setup-<version>.exe` and its `.sha256`. The version comes from `Cargo.toml`. The script
links the C runtime into the exe, keeps the folders and user name of the build PC out of it, and stops if
`THIRD_PARTY_LICENSES.txt` is out of date. After changing dependencies, run `python installer\notices.py` and commit
the result.

## Project layout

```
src/main.rs       startup, single instance, crash log, wiring
src/platform.rs   Win32 platform for Slint (layered notch window, Settings window, event loop)
src/notch.rs      notch state machine (hidden / closed / open), hover polling
src/hub.rs        live activities and alerts in the closed notch
src/tray.rs       tray icon, menu and global hotkey
src/config.rs     settings and data files (%APPDATA%\iNotch)
src/*.rs          one module per panel or service (media, audio, clips, weather, ask, …)
ui/app.slint      notch UI; ui/*.slint panels, settings and theme
installer/        Inno Setup script, icon, build and licence scripts
SPEC.md           full specification, design decisions and measurements
```

## Contributing

Issues and pull requests are welcome. Please run `cargo fmt`, `cargo clippy` and `cargo test` before opening a
pull request, and keep the performance goals in [SPEC.md](SPEC.md) in mind: nothing should redraw or poll
while the notch is closed and idle.

## License

iNotch is released under the [MIT License](LICENSE). Third-party components and their licenses are listed in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt). The UI is
made with Slint under its royalty-free license.

iNotch is an independent project. It is not affiliated with, endorsed or sponsored by Apple Inc.; Apple, Mac,
MacBook, macOS and iOS are trademarks of Apple Inc.
