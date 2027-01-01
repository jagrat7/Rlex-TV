---
name: verify-rlex
description: Drives the real Rlex desktop app (Rust, Rune UI) with throwaway data, on a hidden Linux desktop or on Windows, and captures proof. Use to verify a change to Rlex's UI, library scanning, sources, playback, resume or saved files, to reproduce a bug, to check the Windows installer, or to take before/after screenshots for a PR.
---

# Verify Rlex

`scripts/verify/rlex` starts a private copy of Rlex inside a headless Sway, with its own home,
data folder and D-Bus session. You click and type by accessible name. The user's desktop,
library and history are never touched.

What to drive for each feature: [`docs/features/README.md`](../../../docs/features/README.md).

```sh
R=scripts/verify/rlex     # from the repo root; `$R --help` lists every command
```

## Launch

```sh
$R up             # builds, then starts with a four-file library and a local source to add
$R up --empty     # the same with no library folder, as a first launch
```

`ready:` means the window answers and the first library scan is saved. It also prints the
fixture source's address, the library folder and the evidence folder. A cold build takes
several minutes, so run the first `up` in the background or with a long timeout.

- After changing code: `$R down`, then `$R up`.
- To check that something was saved: `$R restart` reopens Rlex on the same data.
- To run side by side with another agent: `export RLEX_VERIFY=some-name` first. Each name has
  its own data, ports and desktop. Never drive or stop a name you didn't start.

Linux; for Windows see [below](#windows). Needs `sway`, `grim`, `wtype`, libmpv, `ffmpeg`, `at-spi2-core`,
`python-gobject` and a Vulkan driver; `doctor` names what's missing. Titles and posters come
from Cinemeta, so it needs the network too.

**Never run `target/debug/rlex` yourself without `--snap` or `--tree`.** It opens a window on the
user's desktop and writes to their real library.

## Doctor

```sh
$R doctor         # read-only; exits 1 if anything fails
```

Run it before the first drive and whenever something looks off. It checks the tools, that the
process is yours and built from the current source, that the window answers, that the fixture
source is served, and that the data is throwaway.

## Drive

```sh
$R tree                        # everything on screen: role, 'name', (x, y, width, height)
$R tree "Resume"               # only names containing this; exits 1 if there are none
$R click "My Library"          # exact name; --has for part of one, --role, --nth to choose
$R type "big buck bunny"       # into whatever has the keyboard
$R key ctrl+f                  # Escape, Return, ctrl+2, ctrl+comma ... (XKB key names)
$R wait "Season 1"             # until it shows; --gone until it goes; --timeout 60
$R scroll 400                  # wheel over the middle of the window
$R point                       # moves the mouse, which brings back a playing video's controls
```

- `click` moves a real pointer and scrolls the page to reach the element. Take names from
  `tree`; don't guess coordinates.
- A sheet or dialog hides the page behind it from `tree`, as it does from a screen reader.
  Close it (`$R click Close`) to reach the page.
- For anything that loads, `wait` for text. Don't sleep, except to let a video play.

**Headless renders** suit states a window can't reach (the folder picker, the remove dialog):

```sh
$R snap remove --scene remove --at 1                 # scenes: apps/desktop/src/shell/dev.rs
$R snap picked --scene library --script taps.json --at mark:end+3
```

They read this instance's data but never save, so they prove how something looks, not that it
was stored. The binary's own `--help` lists the script events.

## Evidence

```sh
$R shot after-marking          # after-marking.png and after-marking.txt (the tree)
$R data watch                  # dumps watch/library/matches/tracks from rlex.db, or prints settings.json/sharing.json
```

Everything lands in `target/verify/<time>-<name>/`, which git ignores and `cargo clean` deletes.

- Go through what the user does: clicks and keys, not edits to the JSON files.
- Capture the state before the action and after it, not only the final screen.
- Check the side effect as well as the screen: the saved file, or
  what's there after `restart`.
- The local source is the only mock. It speaks the Stremio addon protocol, the same boundary
  a real source sits behind. Cinemeta and libmpv are real, but there's no sound device.
- Look at each screenshot before you cite it, and say what you didn't verify.

## Cleanup

```sh
$R down
```

Always run it, after failures too. It stops only the processes `up` started, deletes the
scratch folder in `/tmp`, adds the logs to the evidence, and keeps the evidence.

## Windows

Use it for what only Windows can show: the installer, shortcuts, the console, icons, the firewall,
`rlex.exe` finding its DLLs, and anything under `cfg(windows)`. It needs a signed-in Windows desktop
with no Rlex on it, best a virtual machine you can put back to clean. If a `windows-testing` skill is
available, it has one.

**Get a build.** Nothing here cross-compiles. Push the branch, then:

```sh
gh workflow run release.yml --ref BRANCH -f version=0.0.2    # any unreleased version; about 12 minutes
gh run download RUN_ID -n rlex-windows-x64                   # the installer and the zip
```

Off `main` this never publishes. A pull request that touches the build makes the same files.

**Launch and drive.** Copy `scripts/verify/` and `assets/test/` to the computer, keeping their paths,
and install Rlex. In PowerShell there:

```powershell
$R = 'scripts\verify\rlex.ps1'       # `Get-Help $R` lists every command
& $R up                              # the installed Rlex; -Exe PATH for an unzipped one
& $R doctor
& $R tree "My Library"
& $R click "My Library"
& $R wait "Zorbl Quux"
& $R shot library                    # to %USERPROFILE%\rlex-evidence
& $R data settings.json               # or rlex.db (copies the database and WAL into evidence)
& $R down                            # deletes the throwaway data, keeps the evidence
```

- Rlex on Windows always uses `%APPDATA%\rlex`. `up` refuses if it exists; never delete it to get past
  that on somebody's own computer.
- `click` uses the real mouse, so an element has to be on screen: `key '{PGDN}'` scrolls. `key` takes
  SendKeys' notation.
- Run it as a normal user. As administrator, a missing permission doesn't show.
- A firewall question covers the window, and clicks go to it. It's part of what the user sees:
  capture it, then answer it.

**The installer.** `scripts\verify\installer.ps1 -Setup NEW.exe -Older OLD.exe` installs, opens,
upgrades and uninstalls, checking files, shortcuts, Installed apps and settings. Every CI build runs
it. CI's computer already has Microsoft's runtime, so only a clean Windows proves that Rlex starts
with the files it ships.
