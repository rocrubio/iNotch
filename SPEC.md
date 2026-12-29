# iNotch — Specification (v1)

Status: **draft for review** · Last updated: 2026-12-07

A MacBook-style notch for Windows: an Apple-ish notch (colourful by default, optional monochrome) at the top of
the main screen that shows live activity and opens into a set of panels.
Reference projects: [V-Notch](https://github.com/w0otdev/V-Notch) (Apache-2.0) and
[L4-Windows-NotchBar](https://github.com/Linux5Real/L4-Windows-NotchBar) (GPL-3.0). They are
used as references only; no code is copied from L4.

---

## 1. Goals and non-goals

**Goals**
1. **Smallest possible RAM and CPU.** Targets: ≤ 40 MB RAM at idle, ~0 % CPU while closed.
2. **Apple-ish design.** Apple-style colours (or monochrome by setting), smooth spring motion, clear type.
3. The panel set in §5, nothing more.

**Non-goals (v1)**
- No Spotlight / launcher search.
- No file or unit converter.
- No lyrics, no Liquid Glass / GPU blur effects.
- No risky or undocumented Windows switches (Do Not Disturb, Night light).
- No hiding of Windows' own notification popups (planned for later, see §10).
- No auto-updater; updates are manual (new installers on GitHub Releases).
- English only, main screen only.

## 2. Tech stack

| Layer | Choice |
|---|---|
| Language | Rust (stable) |
| UI | Slint 1.x (royalty-free license; its section 2b is met by the "Made with Slint" badge on the README and release page) |
| Windows APIs | `windows` crate (Win32 + WinRT) |
| Font | Segoe UI Variable (ships with Windows 11, nothing to bundle) |
| Icons | Segoe Fluent Icons (system font, zero size; Segoe MDL2 Assets on Windows 10, which lacks it) for symbols; Fluent UI System Icons paths for the panels |
| Weather | Open-Meteo forecast + geocoding (free, no key) |
| AI | Picked in Settings: OpenRouter, OpenAI, Anthropic, or any OpenAI-compatible server |

**Performance rules**
- One fixed-size, transparent, frameless, always-on-top window. The notch shape morphs inside it, and the window itself never resizes.
- Clicks pass through everywhere except the notch shape. A cursor-polling thread toggles this: ~60 Hz near the notch, slower when the cursor is far away.
- Nothing redraws while the notch is closed and idle.
- Panel workers (hardware sampling, weather refresh and so on) run only while their panel is open, or when a live activity needs them.
- Renderer (decided in M0): Slint's **software renderer** on a custom Win32 platform layer. The notch is a
  per-pixel-alpha layered window (`UpdateLayeredWindow`), so transparent pixels are click-through for free.
  No GPU context, no WebView. Animation frames are paced with `DwmFlush`.
- Measured in M0 (release build): 8.6 MB exe, ~1–3 MB private memory (Task Manager), ~21 MB working set
  incl. shared system DLLs/fonts, ~0.1 % CPU idle, ~30 ms CPU for one open+close animation.
- Measured in M1 (release build, all four M1 panels live): 7.9 MB exe, ~5–6 MB private memory,
  ~27–30 MB working set, 0.03 % CPU hidden, ~0.1 % CPU open on Control Center or the Mixer.
- Measured in M2 (release build, 8 logical cores): 8.2 MB exe, ~6.5 MB private memory, ~30 MB working set,
  ~0.07 % CPU hidden (mostly the notification check) plus ~0.005 % in Windows' notification service.
- Measured in M3 (release build, 8 logical cores, notch closed): ~6.4 MB private memory, ~43 MB working set,
  ~0.05 % CPU. The window layer pushes only the changed rectangle to the compositor
  (`UpdateLayeredWindowIndirect` with a dirty rect), so the music waveform costs ~0.005 %. *M3 finding:* the
  shell's drag-image helper (`IDropTargetHelper`) keeps a shell worker thread busy while it exists, so it is
  created per drag, not at startup (that alone was ~0.1 % CPU and ~4 MB).
- Measured in M4 (release build, 8 logical cores, notch closed): 9.9 MB exe, ~7 MB private memory, ~30 MB
  working set, 0.04–0.14 % CPU (idle readings varied that much between runs on the same day; the M3 build
  measured the same range side by side). Weather adds nothing at idle (it fetches only when shown). The
  Hardware panel costs ~0.1 % CPU while open; its sampler is a child process (see Hardware), so closing the
  panel gives all its memory back.
- Release builds write a separate `inotch.pdb` (line tables only) and log panics with a backtrace to
  `%APPDATA%\iNotch\crash.log`.

## 3. The notch

### Shape
- A **notch, not an island**: fused to the top edge of the screen, with flat top corners that curve outward into the screen edge ("ears") and rounded bottom corners.
- Closed size ≈ MacBook notch proportions (about 200 × 32 px at 100 % scale, DPI-aware).
- Opening morphs the same shape into the panel size. All panels share one width so the panel row
  never jumps; each panel has its own height. *M9:* the width (504 px) just fits the panel row with all
  13 panels plus pin, Settings and Quit, and stays the same when panels are hidden: panel buttons are packed
  on the left, pin, Settings and Quit on the right.

### Visibility modes (Settings, also asked during setup)
- **Auto-hide** (default): the notch is hidden. It slides in when the cursor nears the top edge of the screen around the notch, or when a live activity starts. *M10:* with **Hide while music plays** on (off by default), music alone neither keeps the notch on screen nor brings it out (§12.4).
- **Always visible**: a plain black notch is always shown.

### States
```
hidden ──cursor near top──▶ closed notch ──cursor over notch──▶ open panel
  ▲                             │                                  │
  └──cursor leaves (grace)──────┴──────cursor leaves (grace)───────┘
Ctrl+Alt+Space: toggles open/closed directly.
Pinned: the panel stays open when the cursor leaves; Esc or the hotkey closes it and unpins it.
```
- **Hold**: while dragging (a file to the shelf, the music seek bar), the panel stays open even if the cursor slips out.

### Live activities in the closed notch
The closed notch shows content only if something is "running"; otherwise it hides (auto-hide) or stays plain black (always visible).
Priority when several are active, highest first:
1. Ringing alarm or finished timer (stays until dismissed: **Stop**, plus **+1 min** for timers or **Snooze** (9 min) for alarms; the sound stops after 60 s, the alert after 5 min)
2. Incoming notification (a 5 s banner: app icon, app, title, first line; then returns to the next activity)
3. Charging (4 s flash with the charge level when the charger is plugged in)
4. Running timer (countdown)
5. Music playing (album art at the far left, a 5-bar waveform flush with the far right in the artwork's accent colour; it animates only while music plays and the notch is closed, repainting just its own few pixels)

While any of these is live the notch stays visible, even in auto-hide mode (except music with *Hide while music plays*, *M10*). Clicking a live activity opens
its panel (banner → Notifications, timer/alert → Timer & Alarms, music → Music). Hovering does not open the
notch while an alert shows, so its buttons can be clicked.

### Which panel opens
- Opens on **Overview** by default.
- If the notch is reopened **within 5 s** of closing, it opens on the last panel viewed.

## 4. Layout of the open notch

```
┌────────────────────────────────────────────┐  ← top edge of the screen
│  ⌂  ◐  ♫  🔔  ✎  ☑  📋  🗂  ⏱  ✦  ☁  ▤  │ 📌 │  ← panel row + pin (icons only; active one highlighted)
│────────────────────────────────────────────│
│                                            │
│                panel content               │
│                                            │
└────────────────────────────────────────────┘
```
- The panel row starts **right at the top edge**. No empty band is kept for the closed notch's
  height, even when live info is running (the live info lives in the panels while open).
- Users can **reorder and hide** panels in Settings. **Overview is mandatory** and always first.
- **Pin** is a small icon at the right end of the panel row, separated by a thin divider, so it is
  available on every panel. It is filled when pinned.
- **Pin · Settings · Quit** sit at the right end of the panel row, on every panel (*M9*; before, Quit and Settings were only on Overview). The **battery** shows only on Overview, in the clock card, drawn like the iOS status bar's (*M10*, §12.1).

### Colour
- **Default: colourful, Apple style.** Colours are Apple's HIG system palette (dark variants on the
  black notch; light/dark variants in Settings). Each panel has its own accent, shown on its icon in the
  panel row and on its icon in Settings: Overview blue, Control Center gray, Mixer purple, Music pink,
  Notifications red, Notes yellow, To-dos green, Clipboard teal, Shelf brown, Timer orange, Ask indigo,
  Weather cyan, Hardware mint. Weather uses sky gradients by condition, music tints from the album art,
  and toggles use Apple-like accents (blue Wi-Fi/Bluetooth, orange airplane, indigo dark mode).
  The notch body is black by default (see Light notch).
- **Setting "Black & White"** (was "Monochrome"): everything pure black and white (black on the light notch), the weather included. The accent is not used.
- *M7:* **Accent colour** in Colour mode: **Multicolour** (a gradient swatch, the default: Apple's palette, coloured panel icons, album tints) or one of 10 (White, Blue, Teal, Green, Yellow, Orange, Red, Pink, Purple, Indigo). A single accent draws all text, glyphs, tab icons and controls in tones of it (full, then blended toward the notch for secondary and tertiary text; cards get a faint wash), with lighter tints on black and Apple's higher-contrast shades on the light notch. White is black on the light notch. The **Weather panel keeps its own colours** with any accent; its Overview tile follows the accent like the rest.
- *M7:* **Light notch**: a warm beige-gray body (`#E3DFD7`), lighter cards, Apple's light palette and dark text (or the accent). Album tints become a pale wash of the album colour. The weather sky cards keep their colours (pale with black text in Black & White).

## 5. Panels

| # | Panel | Summary |
|---|---|---|
| 1 | **Overview** (mandatory) | At-a-glance view. A clock card, digital or an analog face like Apple's Clock widget (Settings › Appearance), with weekday, date and battery (hidden on PCs without one; opens Battery settings). Tiles: weather (city, temperature, condition, high/low and the next hours, like Apple's medium widget), now playing (art, title, play/pause), next alarm/timer, top 3 to-dos. A V-Notch / L4 mix, more Apple-like. |
| 2 | **Control Center** | macOS-style modules (*M10*, §12.2). Wi-Fi and Bluetooth tiles with their status, now playing (previous / play-pause / next), Display and Sound capsule sliders (the Sound module names the output device and opens Sound settings), and a row of airplane mode, dark/light mode, **Mixer** (opens the mixer subpanel), screenshot (opens Snipping Tool), lock and sleep. Brightness is the laptop screen's; external monitors only with DDC/CI. The Wi-Fi tile shows the connection profile's name, which needs no location permission, or "Connected"; it is read only while the panel shows. *M1 findings:* power mode and output-device switching only have undocumented Windows APIs, so per "avoid risky ones" they are left out: the output chip shows the current device and opens Sound settings, and the battery chip on Overview opens Battery settings. Airplane mode is "all radios off" through the documented Radios API (Windows' own airplane switch has no public API). |
| 2a | **Volume Mixer** | Also its own panel. A volume slider and mute for each app with an audio session, plus a master slider (the Control Center's capsule slider). |
| 3 | **Music** | Any Windows media session (Spotify, browsers…). Album art, title, artist, progress/seek, previous / play-pause / next. No lyrics. |
| 4 | **Notifications** | Windows notifications appear in the notch (a banner in the closed notch plus a list here, newest first, with app icon, relative time, dismiss and Clear all; a red dot on the panel icon marks unread ones). The history is **cleared at every restart**. Needs the one-time Windows notification-access permission; without it the panel shows a button to Windows Settings. *M2 finding:* without package identity Windows refuses the change event (0x80070490), so iNotch polls: every 5 s, every 1.5 s while this panel is open, every 30 s after 3 min without input. A poll first checks only the count and the newest id; the full list is read only when they change. *M8:* a toast with a banner arrives within ~0.3 s: Windows shows banners in ShellExperienceHost's `Windows.UI.Core.CoreWindow`, and an out-of-context WinEvent hook limited to that process (`EVENT_OBJECT_SHOW`/`LOCATIONCHANGE`; the "New notification" rename comes from explorer, so it is not used) wakes the poller at once, with 3 quick re-checks. Polling still covers toasts without a banner (Do Not Disturb, full screen). |
| 5 | **Notes** | Up to **5 notes**, kept across restarts (`notes.json`, saved 0.8 s after typing stops). A list on the left (title = first line, last edit time) and an editor on the right. When 5 exist, the "New note" button disappears; notes can still be edited or deleted. Empty notes are dropped when the notch closes. |
| 6 | **To-dos** | Simple checklist: add (Enter), check, delete, "Clear done". A checked item moves to the end of the list; unchecked, it goes back above the done ones. Up to 50, kept across restarts (`todos.json`). Reordering comes later. |
| 7 | **Clipboard** | History of copied **text, images and files**, newest first, up to 50 items. Kept across restarts, **encrypted (DPAPI)**: the list in `clipboard.dat`, each image (as PNG, with a small thumbnail) and each copy of files in its own file under `clips\`. *M6:* images and files are kept **up to 50 MB per copy** (1 GB for all of them; past it the oldest unpinned go). File copies over 50 MB, and copies that include folders, are kept as links to the originals only. Clicking a file item puts the originals back if they are unchanged, otherwise the kept copies (written to `%TEMP%\iNotch`, cleared at the next start); pasting always copies, never moves. Images go back as a bitmap and PNG. Encoding (WIC) and file backups run on a worker thread. Each item is deleted **48 h after being copied** unless the user pins it (**keep**). Clicking an item copies it again (without reordering the list). Event-driven (`AddClipboardFormatListener`), no polling. Copies marked private skip the history, using the formats Windows' own history honours (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory` = 0, `Clipboard Viewer Ignore`). |
| 8 | **Shelf** | Drop files on the notch to park them (the shelf stores paths only; files are not copied). Dragging files onto the notch opens it on the Shelf. Drag one out to drop it elsewhere (the target decides copy or move), and it is removed from the shelf; double-click opens it. Up to 30 items, cleared at restart. |
| 9 | **Timer & Alarms** | Up to 5 countdown timers (stepper + presets 1/5/10/25/60 min; pause, resume, cancel) and up to 8 clock-time alarms (hour/minute steppers; once or daily; on/off switch; delete). Alarms persist in `alarms.json`, timers do not. They fire only while iNotch is running, with the Windows "Alarm01" sound. A ringing item shows in the closed notch until dismissed. Scheduling uses one wake-up for the next deadline, and the countdown only ticks while a timer runs. Labels and repeat-by-weekday come later. Overview's **Up Next** tile shows the running timer or the next alarm. |
| 10 | **Ask (Matthew)** | Chat with an AI model. The assistant is named **Matthew**. Streaming responses. Cleared on close by default; a **"permanent chat"** toggle keeps it (stored encrypted). API keys entered in Settings, stored in Windows Credential Manager. *M4:* "close" means quitting iNotch: the chat survives the notch closing (a reply can still be streaming). Settings › Ask, as in L4: a provider switch (OpenRouter | ChatGPT | Claude | Custom), each with its own API key (`iNotch/<provider>` in Credential Manager), model ID and effort (Low/Medium/High/XHigh, default Medium); Custom adds an OpenAI-compatible base URL (https, or http on localhost; the key is optional there). Defaults: `openrouter/auto` and `claude-opus-5-5`. The notch header shows Matthew with the model ("typing…" while a reply streams); clicking it opens Settings. *M9:* the chat is drawn as messaging-app bubbles with tails and a time stamp: yours on the right in the accent tint, Matthew's on the left. OpenRouter, OpenAI and Custom use `/chat/completions` (effort as `reasoning.effort` or `reasoning_effort`); Claude uses the Messages API (`output_config.effort`, server-side fallbacks on for the models that support them). A model that rejects the effort setting is asked again without it. Replies stream over server-sent events and can be stopped; heavy Markdown (headings, bold markers) is tidied into plain text. |
| 11 | **Weather** | A city the user picks. Current conditions plus hourly and 7-day forecast. L4's content in Apple Weather style (sky gradients by condition; monochrome if set). *M4:* data from Open-Meteo (forecast + geocoding, no key), fetched only when Overview or Weather is shown and the last result is over 15 minutes old; cached in `weather.json`. City search and °C/°F live in Settings › Weather. HTTPS goes through WinHTTP (part of Windows), so no TLS library ships in the exe. |
| 12 | **Hardware** | Basic and close to L4: CPU %, RAM, GPU % and VRAM, network up/down, ping. Small graphs while the panel is open. No FPS / gaming mode. *M4:* CPU (`GetSystemTimes`), memory (`GlobalMemoryStatusEx`), GPU load and VRAM in use (the "GPU Engine" / "GPU Adapter Memory" performance counters, as Task Manager), total VRAM (DXGI), network (`GetIfTable2`, physical adapters) and ping (`IcmpSendEcho` to api.open-meteo.com, so no new destination). Sampling runs once a second in a child process (`inotch.exe --hardware-sampler`) that exists only while the panel is shown: the performance-counter library keeps ~3.5 MB of tables for the life of any process that used it. |

## 6. Other parts

### Settings window (separate window, macOS System Settings style)
*M10* (§12.3): no Windows title bar; yellow, green and red window buttons at the top right; a floating sidebar with a search field; a resizable window that keeps Windows' snapping, shadow and rounded corners. Sections: General (visibility mode, hide while music plays, start with Windows, tray icon, hotkey), Appearance (dark or light notch, Colour or Black & White, accent colour, digital or analog Overview clock, live preview), Panels (reorder by dragging a handle, hide; Overview stays first and shown; hidden panels keep their live activities), Weather (city, °C/°F), Ask (provider, API key, model, effort, permanent chat), Clipboard (history size and Clear History; pinned items with unpin/delete), Notifications (access status, button to Windows Settings), About (version, credits incl. a "Made with Slint" row, licenses). Slint's `AboutSlint` widget is not used: it needs SVG decoding, about 44 more crates, and small size is a goal.

### First-run setup
A short wizard that asks for:
1. Start with Windows?
2. Visibility mode (auto-hide / always visible)
3. Weather city
4. Notification access (opens the Windows permission prompt)

The AI provider and key are added later in Settings. *M5:* it covers the Settings window at first launch: a welcome, one step per question, then "Open the Notch". Closing the window also ends it; it is not shown again.

### Tray icon
Shows that iNotch is running. Left click opens the notch. Right click opens a menu: Open, Settings, Start with Windows ✓, Quit. It can be hidden in Settings.

### Typing in the notch
The notch never takes the keyboard on hover. Clicking a text field (Notes, To-dos) gives it the keyboard;
while it has it, the notch stays open even if the cursor leaves. Clicking elsewhere ends that (normal hover
rules again), and **Esc** closes the notch. On close, the keyboard goes back to the window that had it.

### Global hotkey
`Ctrl+Alt+Space` toggles the notch (open on Overview, or on the last panel if reopened within 5 s).

### Quit
The Quit button on Overview and the tray's Quit fully end the process.

## 7. Data and privacy
- Everything is local: `%APPDATA%\iNotch\` (settings, notes, to-dos, alarms, panel order).
- Encrypted with DPAPI (bound to the Windows user): clipboard history (`clipboard.dat` and `clips\`), permanent chat (`chat.dat`).
- Secrets (AI API keys) go in Windows Credential Manager.
- Network traffic only goes to Open-Meteo (weather, city search, and the Hardware panel's ping) and the AI provider picked in Settings (only when Ask is used). No telemetry.

## 8. Milestones
| | Scope | Done when |
|---|---|---|
| **M0** ✅ | Toolchain, window, notch shape, hover/visibility states, click-through, tray, hotkey, Settings window stub | The notch opens and closes smoothly; idle RAM/CPU measured against targets |
| **M1** ✅ | Overview, Music, Control Center, Volume Mixer; macOS-style Settings; Apple colour palette | Media + system controls work |
| **M2** ✅ | Notifications, Timer & Alarms, live activities in the closed notch | Toasts and alarms appear in the notch |
| **M3** ✅ | Notes, To-dos, Clipboard, Shelf | Persistence + 48 h clipboard expiry work |
| **M4** ✅ | Weather, Hardware, Ask (Matthew) | All 12 panels done |
| **M5** ✅ | Full Settings, first-run setup, installer | Installable build |
| **M6** ✅ | Clipboard images and files (up to 50 MB per copy) | Copied images and files come back with a click, also after the originals are gone |
| **M7** ✅ | Style: accent colour (10), light notch, Black & White | Every panel readable in each mode |
| **M8** ✅ | Filled vector panel icons (Fluent UI System Icons, MIT), notifications within ~0.3 s of the banner | Notch shows a toast as its banner appears |
| **M9** ✅ | Restyled Overview (large clock card, weather, Up Next, Now Playing), Control Center (named round toggles, tall brightness/volume sliders that drag relatively, named round shortcuts), Mixer (Control Center-style capsule sliders, name and level beside each), messaging-style Ask chat; done to-dos move to the end of the list; compact panel row with pin, Settings and Quit; analog clock option; Settings panels reorder by drag and drop; scrolling lists end in rounded corners. Volume changes are applied on a worker thread, so sliders follow the cursor | Panels match the new design |
| **M10** | Version 1.0.0 (§12): iOS-style battery, macOS-style Control Center, macOS System Settings window, *Hide while music plays*, own installer and uninstaller, fix for the crash on display scale change | §12.8 passes |

## 9. Risks
- **Notification access** for an app without package identity (verified in M2): reading works, the change event does not, so iNotch polls cheaply and watches for toast banners (see Notifications). Package identity (a sparse or MSIX package) would unlock the live event, but every such package must be signed with a trusted certificate; the M5 installer is a per-user Inno Setup installer instead (`installer/`), so polling stays until iNotch has a code-signing certificate.
- **An intermittent release-only crash** (abort, `0xc0000409`) was seen twice while idle (once on M1, once on M2) and not reproduced in a stress run. The crash log above is in place to catch it.
- **Display scale change** (*M10*, fixed): drawing between `WM_DPICHANGED` and the re-placement of the window used a buffer smaller than Slint's size and aborted (§12.6).
- **External monitor brightness** depends on DDC/CI support of the monitor.
- **Slint polish**: the notch morph and spring animations must feel Apple-like. Prototype them in M0 before building the panels.

## 10. Later (not v1)
- Hide Windows' own notification popups while iNotch is active.
- Auto-updater.
- More languages, multi-monitor.

## 11. Open questions
None right now.

## 12. Version 1.0.0 (M10)

This section wins over anything above that disagrees with it. When M10 is built, the older sections are
brought in line with it.

Rules for all of it: nothing polls or redraws while the notch is closed and idle; no Apple fonts, SF Symbols,
logos or artwork (system Segoe fonts, Fluent UI System Icons (MIT) or own drawings only); no new network
destinations; English only.

### 12.1 Battery (Overview)
- An iOS status bar battery: a solid rounded body with a small terminal at its right, the level as a brighter
  fill over a dimmer track, and the number (no % sign) centred inside. Drawn with shapes, not a font glyph.
- Charging: green fill and a small bolt beside the number. 20 % or less and not charging: red. Otherwise the ink.
- The number is readable at every level (1, 9, 20, 55, 100), charging or not, on the dark and light notch, in
  Black & White and with an accent.
- Shown with both the digital and the analog clock; a click still opens Battery settings; hidden without a battery.

### 12.2 Control Center
- macOS-style modules, with every control it had: Wi-Fi, Bluetooth, airplane mode, dark mode, brightness,
  volume and mute, now playing with previous / play-pause / next, Mixer, Screenshot, Lock, Sleep, and the output
  device (opens Sound settings).
- Wi-Fi and Bluetooth are wide tiles: round icon, name, status under it. Wi-Fi's status is the network name only
  if Windows gives it without a location prompt or permission, else "Connected" / "Not Connected" / "Off".
- Display and Sound are horizontal modules, each with a title and a thick capsule slider that drags relatively,
  as today. Without brightness support the Display module looks disabled.
- One grid: one gap value everywhere, equal outer margins, one corner radius per kind of element, modules in a row
  share top and bottom edges, icons share one optical size, text shares baselines. No clipped or crowded text,
  including long song titles, network names and device names, and with no music playing.
- The panel height may change; the notch width (504 px) may not.

### 12.3 Settings window
- A full macOS System Settings look without the Windows title bar, light and dark following Windows.
- Window buttons are 12 px coloured circles at the top right in Windows order: yellow minimise, green
  maximise/restore, red close in the corner. Their symbols show on hover; they are gray while the window is inactive.
- The window still drags by its top area, double-click there maximises, it resizes from every edge and corner,
  snaps (Win+arrows, drag to the edge), does not cover the taskbar when maximised, closes with Alt+F4, has rounded
  corners and a shadow, and works at 100–200 % display scale and when the scale changes.
- A floating rounded sidebar with a search field on top. Search matches page names and setting names
  case-insensitively, lists the matches, and a click opens the page. No match says so.
- Pages: title in the toolbar, inset grouped rows, small macOS switches, pop-up menus for choices with several
  options, consistent control heights and right alignment. Every current setting stays and still works.
- The first-run setup uses the same window and look.

### 12.4 Hide during music
- Settings › General: a switch "Hide while music plays", off by default, stored as `hide_during_music` in
  settings.json (older files load as off). It applies to auto-hide and is disabled with "Always visible".
- On: music alone no longer keeps the closed notch on screen or brings it out. The cursor at the top edge does, and the
  notch then shows the music activity as usual, and hides again after the usual grace. Alerts, banners, charging and
  running timers still show themselves. Changing the switch while music plays takes effect at once.
- The waveform timer does not run while the notch is hidden.
- The decision is a pure function with unit tests.

### 12.5 Installer and uninstaller
- Inno Setup with one page of its own for each: logo, title, version, tagline, a switch, one blue button and a quiet
  one. Always dark, with Apple's dark system colours, English only. Per user, no admin rights, same AppId as 0.1.0.
- Setup: desktop shortcut switch (off), Install (or Update over an older version), progress, then "iNotch is ready"
  with Open iNotch / Close. Errors have their own page with Try again.
- A running iNotch, 0.1.0 included, is asked to quit cleanly and never killed; if it stays open, a page says so.
- Uninstall: "Uninstall iNotch?", a switch "Also delete my iNotch data" (off) with a note of what that is, then
  progress and the result. The data is `%APPDATA%\iNotch`, `%TEMP%\iNotch` and the API keys iNotch stored in Credential Manager.
  The "Start with Windows" entry is always removed. Silent runs never delete data.
- `/VERYSILENT` install and uninstall work without any window.
- The installed folder has the licence, the third-party notices and the full licence texts of all crates in the exe.
- Output: `dist\iNotch-Setup-1.0.0.exe`. No path of the build PC or user name inside the shipped files.

### 12.6 Crash on display scale change
- When Windows changes the display scale, the notch window's size, buffer and Slint's size stay in step, so drawing
  never gets a buffer smaller than the window. The notch ends up at the right size, centred at the top.

### 12.7 Release details
- Version 1.0.0. Author and publisher everywhere: `rocrubio`.

### 12.8 Checks
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build --release`,
  `installer\build.ps1`.
- `cargo test ui_shots -- --ignored` renders Overview, Control Center and every Settings page to PNGs in
  `target\ui-shots` with made-up data, in dark, light and Black & White, at 100 % and 150 %.
