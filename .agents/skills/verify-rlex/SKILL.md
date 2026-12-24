---
name: verify-rlex
description: Drives the real Rlex desktop app (Rust, Rune UI) on a hidden desktop with throwaway data, and captures proof. Use to verify a change to Rlex's UI, library scanning, sources, playback, resume or saved files, to reproduce a bug, or to take before/after screenshots for a PR.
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

Linux only. Needs `sway`, `grim`, `wtype`, `mpv`, `ffmpeg`, `xdg-utils`, `at-spi2-core`,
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
$R player                      # the video player's command line; --quit closes the player
```

- `click` moves a real pointer and scrolls the page to reach the element. Take names from
  `tree`; don't guess coordinates.
- A sheet or dialog hides the page behind it from `tree`, as it does from a screen reader.
  Close it (`$R click Close`) to reach the page.
- For anything that loads, `wait` for text. Don't sleep, except to let a video play.

**Headless renders** suit states a window can't reach (the folder picker, the remove dialog):

```sh
$R snap remove --scene remove --at 1                 # scenes: src/ui/dev.rs
$R snap picked --scene library --script taps.json --at mark:end+3
```

They read this instance's data but never save, so they prove how something looks, not that it
was stored. The binary's own `--help` lists the script events.

## Evidence

```sh
$R shot after-marking          # after-marking.png and after-marking.txt (the tree)
$R data watch.json             # prints and keeps settings.json, library.json or watch.json
```

Everything lands in `target/verify/<time>-<name>/`, which git ignores and `cargo clean` deletes.

- Go through what the user does: clicks and keys, not edits to the JSON files.
- Capture the state before the action and after it, not only the final screen.
- Check the side effect as well as the screen: the saved file, the player's command line, or
  what's there after `restart`.
- The local source is the only mock. It speaks the Stremio addon protocol, the same boundary
  a real source sits behind. Cinemeta and mpv are real.
- Look at each screenshot before you cite it, and say what you didn't verify.

## Cleanup

```sh
$R down
```

Always run it, after failures too. It stops only the processes `up` started, deletes the
scratch folder in `/tmp`, adds the logs to the evidence, and keeps the evidence.
