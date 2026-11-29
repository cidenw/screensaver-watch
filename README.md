# Screensaver Watch

A tiny Windows overlay that shows **how long until your screensaver starts** and **which programs are holding it off**. One self-contained exe of about 350 KB, no installer, no runtime, nothing written to the registry.

Developed with [Claude](https://claude.com/claude-code). Free for everyone under the MIT licence.

<p align="center">
  <img src="docs/screenshot.png" alt="Screensaver Watch overlay showing a 01:00 countdown and the power requests list" width="300">
</p>

## Features

- Live countdown to the screensaver, with a progress bar.
- Turns amber and says **Overdue** when the screensaver should have started but something is blocking it.
- Lists the programs reported by `powercfg /requests`, with the ones that actually block the screensaver (the `DISPLAY` group) highlighted and listed first. Entries that only stop sleep are greyed out.
- **Pin** button (or tray menu) switches between always-on-top and a normal window.
- Lives in the system tray. The tooltip shows the countdown; left-click shows or hides the overlay.
- Drag the overlay anywhere. Position and pin state are saved to `screensaver-watch.ini` next to the exe, so it stays portable.
- DPI-aware, about 2 MB of private memory.

## Download

Get `screensaver-watch.exe` from the [latest release](../../releases/latest) and run it. The exe is not code-signed, so Windows SmartScreen may warn you the first time. Check the published SHA-256 against the release notes if you want to verify the download.

## Usage

| Action | Result |
| --- | --- |
| Drag the panel | Move it |
| **Pin** button | Toggle always-on-top |
| **x** button | Hide to tray |
| Tray icon, left-click | Show or hide the overlay |
| Tray icon, right-click | Menu: show/hide, always on top, relaunch as administrator, exit |

### Seeing the blockers needs administrator rights

Windows only lets elevated processes read `powercfg /requests`. Without admin rights the countdown still works and the blocker section says so. Use the tray menu entry **Relaunch as administrator** to see the list.

## Build from source

Requirements:

- Windows 10 or 11, 64-bit
- [Rust](https://rustup.rs) (stable, MSVC toolchain)
- Visual Studio Build Tools with the "Desktop development with C++" workload (the MSVC linker and a Windows SDK)

```powershell
git clone https://github.com/cidenw/screensaver-watch.git
cd screensaver-watch
cargo build --release
```

The exe is written to `target\release\screensaver-watch.exe`. The C runtime is linked statically (see `.cargo/config.toml`), so it has no Visual C++ redistributable dependency.

If the build fails with `LNK1104` on a deeply nested folder, the path is too long for the linker. Build into a short folder instead:

```powershell
$env:CARGO_TARGET_DIR = 'C:\b\ssw'
cargo build --release
```

## How it works

- Countdown: the screensaver timeout from `SystemParametersInfo` minus the idle time from `GetLastInputInfo`.
- Blockers: `powercfg /requests` is run hidden every 4 seconds on a background thread and parsed.
- UI: a plain Win32 layered popup window drawn with GDI, plus a `Shell_NotifyIcon` tray icon, using the [`windows-sys`](https://crates.io/crates/windows-sys) crate.

## Contributions

This project is published as-is and **is not accepting contributions**. Pull requests and issues are disabled or will be closed without review. You are free to fork it and change it however you like under the MIT licence. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Licence

[MIT](LICENSE)
