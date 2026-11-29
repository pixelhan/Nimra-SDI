# Nimra SDI

A **Dynamic Island style notch for Windows 10/11**. A small island at the top centre of the screen
that brings music, notifications, volume/brightness, file transfer and system info together in one place.

Built with Tauri 2 (Rust + HTML/CSS/JS). The installer is about 1.5 MB and idle CPU usage is around 0.1%.
The interface is available in **English and Turkish** (Settings → Language).

## Features

**Notch**
- Collapsed: clock, album art of the playing song, battery; call timer, focus timer and internet speed
- On hover it grows into a long, slim **preview strip** (date, song, weather, battery, headphones…); click to open the panel
- Volume and brightness changes are shown only in the notch — **the Windows box at the bottom no longer appears**
- Windows notifications in the notch (with the app icon); click to open the app, optionally hide the content
- Hides while you watch full-screen video; FPS strip in games (DirectX), ghost mode
- Themes: black, purple glass, adaptive (takes the colour behind the notch); optional hiding from screen capture

**Panel**
- **Home:** music card, weather (Open-Meteo), calendar and the day's reminders
- **Music:** Spotify, YouTube, etc. — album art, progress, play/pause/next/previous, volume
- **File shelf:** drag files onto the notch, then drop them wherever you like
- **Tools:** clipboard history (passwords are hidden and deleted), focus timer, reminders
- **System:** CPU, GPU, RAM and FPS graphs; battery and Bluetooth devices

**More**
- **Phone file transfer:** via QR code, to/from a phone on the same network; one-time access key, compression,
  resumable uploads, folder sending, progress bar
- **Window pinning:** drag a window onto the notch or press `Ctrl+Alt+P` → always on top
- **Devices:** USB/external drives (safe eject), batteries of connected Bluetooth devices,
  separate left/right/case battery for supported wireless earbuds, the phone's real battery percentage
  (while the transfer page is open)
- Global microphone shortcut (`Ctrl+Shift+M`), call timer, multi-monitor, start with Windows

## Install

Download `Nimra SDI_x.y.z_x64-setup.exe` from [Releases](../../releases) and run it.
It installs for the current user only and does not need administrator rights.

> The installer is not code-signed, so Windows SmartScreen may warn you:
> "More info" → "Run anyway".

## Build from source

Requirements (once):

```powershell
winget install --id Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install --id Rustlang.Rustup
winget install --id OpenJS.NodeJS.LTS
```

Then:

```powershell
npm install
npm run dev      # run in development mode (the first build takes a few minutes)
npm run build    # installer: src-tauri/target/release/bundle/nsis/
npm run preview  # UI preview in the browser with demo controls: http://localhost:5317
```

> Some antivirus programs (e.g. Kaspersky) may block Rust build scripts; if needed, exclude the
> `src-tauri\target\` folder from scanning.

## Privacy and security

- No data is sent anywhere. The only outside connection is the weather: just the location of the chosen
  city goes to [Open-Meteo](https://open-meteo.com/).
- Clipboard history and notification contents are never written to disk; password-manager content is not taken.
- Phone transfer runs only on the local network and only when you start it; the page does not open without the
  one-time key in the QR code, and the server stops after 30 minutes of inactivity. The firewall rule covers only
  this program and the transfer ports and is added with your confirmation (UAC).
- Volume keys are registered as Windows hotkeys; the keyboard is not monitored.

## Project layout

| Path | Contents |
|---|---|
| `src/index.html` | User interface (notch, panel, indicators, settings, English dictionary) |
| `src-tauri/src/` | Rust side (modules below) |
| `src-tauri/assets/aktarim.html` | Transfer page opened on the phone |
| `src-tauri/tauri.conf.json` | Window and installer settings |

| Module | Purpose |
|---|---|
| `lib.rs` | Window, mouse tracking (click-through), tray menu, language |
| `system.rs` | Volume, microphone, audio device, battery, brightness |
| `media.rs` | Now playing (Windows media sessions), album art, controls |
| `osd.rs` | Volume keys and hiding the Windows volume/brightness box |
| `notif.rs` | Reading Windows notifications |
| `perf.rs` | CPU, RAM, GPU, full-screen detection, DirectX FPS (ETW) |
| `devices.rs` | Internet speed, USB drives, Bluetooth batteries |
| `nothing.rs` | Earbud battery over Bluetooth RFCOMM (read only) |
| `transfer.rs` | Phone transfer server |
| `firewall.rs` | Firewall permission (via UAC) |
| `clipboard.rs` | Clipboard history |
| `shelf.rs`, `dropzone.rs` | File shelf, drag and drop |
| `pin.rs` | Window pinning |
| `calls.rs` | App using the microphone (call timer) |
| `look.rs` | Hiding from screen capture, adaptive background colour |
| `display.rs` | Screen selection, start with Windows |
| `shortcuts.rs` | Global shortcuts |

## Known limitations

- FPS is measured only in DirectX (DXGI/D3D9) games and requires administrator rights.
- Notifications from desktop apps without a registered icon show the app's initial instead.
- If Nimra SDI is killed (e.g. from Task Manager), the Windows volume/brightness box stays invisible until
  Nimra SDI is started again or Windows restarts.
- Some internal identifiers and the phone-transfer API paths are still Turkish, as they come from the original
  Local Transfer protocol.

## Acknowledgements

- Nothing/CMF earbud protocol details:
  [r-witz/omarchy-nothing-ear](https://github.com/r-witz/omarchy-nothing-ear) and related discussions.
- Inspiration: NotchPixel, MewNotch.

## License

[MIT](LICENSE)
