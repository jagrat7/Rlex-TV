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

A Cargo workspace of three layers, each using only the ones below it:

- `crates/rlex-core` is the headless backend. It has no UI or GPU code and forbids `unsafe`.
- `crates/rlex-player` is playback: libmpv, the isolated decoder and the video's way to the screen.
- `apps/desktop` is the Rune app, package `rlex`, which is what `cargo run` and `cargo build` build.

`crates/rlex-platform` holds the few Windows calls outside playback that take `unsafe`: a file's ID,
keeping the screen on, the window's icon and the taskbar.

| Path | Does |
| --- | --- |
| **`crates/rlex-core/src/`** | |
| `services/` | App owns preferences, library, watch history, catalog, P2P and sharing services directly. Requests return owned futures for the host to schedule. |
| `addons.rs` | Stremio addon protocol client and types; Cinemeta |
| `cast.rs` | A title's cast, characters and portraits, from TVmaze and Wikidata |
| `ratings.rs`, `episode_ratings.rs` | A title's scores, and its episodes' |
| `tvmaze.rs` | The one TVmaze client, and its rate limit |
| `media_verify.rs` | Whether a download is a video, and what mpv may open for a stream |
| `library/` | The library's types, folder scanning, release-name and quality parsing, Cinemeta and TVmaze matching, matches made by hand |
| `p2p/` | librqbit session, the localhost streaming server and the stream cache |
| `sharing.rs` | Other computers: who may watch from here, pairing, and listing what they share |
| `server.rs` | Sends this library to them |
| `subtitles.rs`, `subtitles/` | Subtitles from outside the video: whether a file is nothing but subtitles, and finding them online |
| `tracks.rs` | The audio and subtitles last chosen, and which tracks of another video match them |
| `watch.rs` | Watch history, resume points, Continue watching |
| `store.rs`, `store/` | Per-profile roots, read-only previews, atomic JSON (`settings.json`, `sharing.json`) and SQLite WAL storage (`rlex.db`) |
| `runtime.rs` | The Tokio runtime |
| **`crates/rlex-player/src/`** | |
| `lib.rs` | Playback with libmpv: commands, status, and pictures for Rune to draw |
| `events.rs`, `seeks.rs` | What mpv says happened, and which seeks are over |
| `mpv.rs` | The parts of libmpv's C API that Rlex uses, and loading it |
| `paint.rs` | The thread that has mpv draw, and what it draws with |
| `gpu/` | mpv's own renderer on the window's graphics card: Direct3D 11 on Windows, OpenGL on Linux |
| `picture.rs` | The video's way to the screen, and drawing it on the processor |
| `remote.rs`, `stream.rs` | [Isolated playback](features/other-computers.md#decoder-isolation) and HTTP range reads |
| `linux.rs`, `windows/` | The sandboxed decoder's launchers, and its sound on Windows |
| **`apps/desktop/src/`** | |
| `app.rs` | The one `App` state and its actions |
| `pages/`, `detail/`, `player/` | Home, Library, Search and Settings; a title's sheet; the player |
| `shell/` | The top bar, widgets, theme, artwork, named scenes, and `Bg`, which runs work on Tokio and hands the result back to the UI thread |
| `instance.rs` | Keeps one Rlex open at a time |
| `awake.rs` | Keeps the screen on while a video plays |
| `native_window.rs` | The window's icon, and hiding the taskbar in full screen, on Windows |

`scripts/guardrails.sh` checks the layout rules: no Rust file over 800 lines, at most 10 files at
the root of `apps/desktop/src/`, no `use crate::*`, a headless `rlex-core`, one Rune rev, and no
backdrop blur on the top bar.

## Tests

```sh
cargo test --workspace                 # unit and Tear property tests
cargo test --workspace -- --ignored    # live checks: Cinemeta, a CC-licensed P2P stream, libmpv
cargo clippy --workspace --all-targets -- -D warnings
scripts/guardrails.sh
scripts/test-tear.sh                   # end to end: random clicks and keys in the real app
```

A plain `cargo test` covers only the desktop app.

Property tests use [tear](https://github.com/anomalyco/tear) (`tear-pbt`, skill in
[`.agents/skills/tear/SKILL.md`](../.agents/skills/tear/SKILL.md)) and run inside `cargo test --workspace`.
Set `PBT_PROFILE=nightly` for 1,000 cases per property, or `PBT_REPLAY=tpbt2_…` to replay a shrunk
failure.

The UI tests drive the real views headlessly through Rune's `Runtime`, on an empty backend.

`scripts/test-tear.sh` needs [Bun](https://bun.sh) and stays out of `cargo test`. It opens the whole
app without a window on a throwaway profile, flips settings, adds and removes a library folder and a
source, and reopens it, in random order. After each step the screen, `settings.json` and `rlex.db`
must match what was chosen. Rlex's internet requests are refused. A failure prints a `tpbt1_…` token;
`scripts/test-tear.sh --replay <token> --twice` plays it again. The host is
`apps/desktop/examples/tear_host.rs`.

### Checking the UI without a window

Every Rune app renders headlessly, so each page can be looked at, and driven, without opening a
window. Named scenes (`apps/desktop/src/shell/dev.rs`) start on a page:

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
