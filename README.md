# PC Monitor

See your FPS, temperatures, and how hard your PC is working, in a small window that stays on top of your games.
Made to be readable without knowing much about computers. For Windows 10 and 11 (64-bit).

![The four overlay levels](docs/levels.png)

*Pictures use sample FPS and processor temperature readings.*

## Get it

1. Download the `.zip` from the **Releases** page and unzip it.
2. Open `PC Monitor.exe`. There is nothing to install.
3. Windows asks for administrator permission. Click **Yes** to see FPS, or **No** to use everything else.

Windows may say "Windows protected your PC", because the app isn't signed with a paid certificate.
You can check your download against the `.sha256` file on the Releases page, or build the app yourself.

### Turn on FPS and CPU temperature

- **FPS:** click **Yes** when Windows asks for permission. Windows only lets administrators count frames.
  The app uses Windows' own events and puts nothing inside your game. If you clicked No, use the **Turn on** button.
- **CPU temperature:** Windows can't read this on its own. Click **Get the processor temperature driver** and install
  [PawnIO](https://pawnio.eu), a free driver made by someone else. This also needs administrator.

PawnIO is optional. It is a hardware driver, and some games' anti-cheat may object to drivers like it.
You can uninstall it from Windows Settings.

## What it shows

- **Games:** FPS, time per frame, and the slowest moments (1% low)
- **Processor:** usage, speed, temperature, power, and each thread
- **Graphics card:** usage and video memory. NVIDIA cards also show temperature, speeds, fan and power
- **Memory:** how much is in use, and what is installed
- **Drives:** activity, read and write speed, free space, temperature and health
- **Also:** network speed, busiest programs, and details about your PC

![The details view](docs/details.png)

## Overlay levels

Press **Ctrl+Shift+F8** to step through them while you play, or pick one in Settings.

| Level | Shows |
|---|---|
| Off | Nothing, until you press Ctrl+Shift+F8 again |
| 1 | Just your FPS |
| 2 | One slim line: FPS, processor, graphics and memory |
| 3 | The normal overlay |
| 4 | Everything: speeds, power, each processor thread and network |

Levels 1 and 2 have no buttons, to stay small. Double-click them to go back to level 3.

## Controls

| Do this | How |
|---|---|
| Change overlay level | Ctrl+Shift+F8 |
| Open or close the details view | Ctrl+Shift+F9, or double-click the top bar |
| Let clicks pass through to your game, or undo it | Ctrl+Shift+F10 |
| Move the window | Drag the top bar, or anywhere on levels 1 and 2 |
| Text size, background, °F, permission question | Settings |

## Good to know

- Some games in exclusive fullscreen cover the window. Use borderless or windowed mode for those.
- No other monitoring program is needed. If MSI Afterburner or HWiNFO (with Shared Memory Support on) happens to be
  running, its sensors are also listed at the bottom of the details view.
- Intel processor temperature, and AMD and Intel graphics, haven't been tested on real hardware yet. Reports are welcome.
- **Updates:** when a new version is out, an **Update** button appears in the overlay (levels 3 and 4) and details view.
- **Privacy:** the only thing the app does online is ask GitHub for the latest version, when it opens and every 6 hours,
  and download it if you press Update. You can turn the check off in Settings. No readings are ever sent.
- Settings are kept in `%APPDATA%\PC Monitor`.

## Build it yourself

Install [Rust](https://rustup.rs), then run:

```powershell
cargo build --release
```

The app is `target\release\pc-monitor.exe`. To save one set of readings to a file, useful for bug reports:

```powershell
.\target\release\pc-monitor.exe --dump readings.txt
```

That file lists your hardware and busiest programs, so read it before sharing it.

## License

[MIT](LICENSE). The PawnIO modules in `assets/pawnio` are [LGPL-2.1](assets/pawnio/COPYING).
