# Development

This document covers building, testing, and releasing Rlex. End-user installation and usage are
documented in the [main README](../README.md).

## Build from source

On Linux, install recent stable Rust with `rustup`, plus the development files for `libxkbcommon`
and Wayland. On Arch Linux:

```sh
sudo pacman -S libxkbcommon wayland
```

On Debian or Ubuntu:

```sh
sudo apt install libxkbcommon-dev libwayland-dev libmpv2 bubblewrap pulseaudio-utils
```

Then run or build Rlex:

```sh
cargo run --release
cargo build --release
scripts/install-desktop.sh
```

To embed an OMDb key in a build, set `RLEX_OMDB_KEY` before building. The key is included in the
binary, so use a key intended for distribution:

```sh
RLEX_OMDB_KEY=your-key cargo build --release
```

## Code

| Module | Does |
| --- | --- |
| `src/state.rs` | The backend: settings, library, history, sources, ratings and the engine; slow work comes back as futures |
| `src/addons.rs` | Stremio addon protocol client and types; Cinemeta |
| `src/cast.rs` | A title's cast, characters and portraits, from TVmaze and Wikidata |
| `src/library.rs` | Folder scanning, release-name parsing, Cinemeta matching |
| `src/torrent.rs` | librqbit session and the localhost streaming server |
| `src/player.rs` | Playback with libmpv: commands, status, and pictures for Rune to draw |
| `src/player/` | [Isolated playback](features/other-computers.md#decoder-isolation), HTTP range reads and the Linux and Windows launchers |
| `src/picture.rs` | The video's way from mpv to the screen |
| `src/sharing.rs` | Other computers: who may watch from here, pairing, and listing what they share |
| `src/server.rs` | Sends this library to them |
| `src/awake.rs` | Keeps the screen on while a video plays |
| `src/window_icon.rs` | The window's icon on Windows |
| `src/tracks.rs` | The audio and subtitles last chosen, and which tracks of another video match them |
| `src/watch.rs` | Watch history, resume points, Continue watching |
| `src/store.rs` | Data paths and atomic JSON files |
| `src/runtime.rs` | The Tokio runtime |
| `src/ui/` | Rune views: one `App` state, pages as view functions, and `Bg`, which runs work on Tokio and hands the result back to the UI thread |

## Tests

```sh
cargo test                 # unit and Tear property tests
cargo test -- --ignored    # live checks: Cinemeta, a CC-licensed torrent, libmpv
```

Property tests use [tear](https://github.com/anomalyco/tear) (`tear-pbt`, skill in
[`.agents/skills/tear/SKILL.md`](../.agents/skills/tear/SKILL.md)) and run inside `cargo test`.
Set `PBT_PROFILE=nightly` for 1,000 cases per property, or `PBT_REPLAY=tpbt2_…` to replay a shrunk
failure.

The UI tests drive the real views headlessly through Rune's `Runtime`, on an empty backend.

### Checking the UI without a window

Every Rune app renders headlessly, so each page can be looked at, and driven, without opening a
window. Named scenes (`src/ui/dev.rs`) start on a page:

```sh
cargo run -- --list-scenes                                    # home, library, search, movie, series, …
cargo run -- --snap home.png --scene home --at 1              # a PNG of the page after a second
cargo run -- --tree series.json --scene series --at 1         # every element: key, rect, text, role
cargo run -- --script nav.json --snap after.png --at mark:end # taps, keys and scrolls, then a PNG
```

A headless run reads your real library and history but never saves anything, and waits for the
network before each frame, so it shows what a window would a moment after launch.

### Driving the real app

`scripts/verify/rlex` runs Rlex in a hidden window with throwaway data, clicks and types by
accessible name, and really plays videos, so saving and resuming can be checked too
(Linux; it uses Sway). `scripts/verify/rlex --help` lists the commands. `scripts/verify/rlex.ps1`
does the same on Windows, with the installed Rlex. Both are explained in the
[verify-rlex skill](../.agents/skills/verify-rlex/SKILL.md), and
[docs/features](features/README.md) has a recipe for each feature.

## Releasing

`.github/workflows/release.yml` publishes builds for three platforms:

- **macOS:** an Apple Silicon app zip. The job checks the architecture, plist and ad-hoc signature. Playback uses Homebrew mpv.
- **Linux:** a tar.gz with `rlex`, its icons and the install script. It uses the system's libmpv.
- **Windows:** an installer, and a zip to run without installing. Both have `rlex.exe` and the
  libmpv it plays with, from
  [media-kit's builds](https://github.com/media-kit/libmpv-win32-video-cmake) (LGPL), pinned by
  version and hash in the workflow. The installer is `assets/windows/rlex.iss`, for
  [Inno Setup](https://jrsoftware.org/isinfo.php), and `scripts/verify/installer.ps1` installs,
  upgrades and uninstalls it on every build. Neither is signed: there's no certificate.

Use patch increments for routine releases (0.0.15 → 0.0.16). The five releases originally
numbered 0.1.0, 0.2.0, 0.2.1, 0.3.0 and 0.4.0 now correspond to 0.0.10 through 0.0.14
in order. Their original source tags and embedded binary versions remain unchanged.

There are two ways to start a release, both from `main`:

- **The button.** Actions → Release → Run workflow, then pick `patch`, `minor` or `major`,
  or type an exact version. The workflow writes the new version into `Cargo.toml` and
  `Cargo.lock`, commits `Release vX` to `main`, and tags that commit. Run `git pull` afterwards.

  ```sh
  gh workflow run release.yml                         # patch: 0.0.15 → 0.0.16
  gh workflow run release.yml -f bump=minor           # 0.2.0 → 0.3.0
  gh workflow run release.yml -f version=1.0.0-beta.1
  ```

- **A version bump.** Change `version` in `Cargo.toml`, run `cargo check` so `Cargo.lock`
  follows, and push or merge to `main`. Pushes that touch `Cargo.toml` without a new version
  release nothing.

A version with a suffix (`0.3.0-beta.1`), or the button's "pre-release" box, makes a
pre-release; anything else is a full release, which `/releases/latest` points to. Bumping a
pre-release finishes it: `patch` on `0.3.0-beta.1` releases `0.3.0`. `scripts/release-version.sh`
works out the next version.

Started on any other branch, the button builds and tests without publishing. Pull requests that
touch the build do the same.
