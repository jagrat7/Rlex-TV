<p align="center">
  <img src="assets/logo/rlex-256.png" width="128" height="128" alt="Rlex">
</p>

# Rlex

A lean media center for the desktop, written in Rust with [Rune](https://github.com/anomalyco/rune),
a GPU-rendered UI framework with its own layout, text and springs.

- **Your folders, like Plex.** Point Rlex at your movie and TV folders. It reads release-style
  and Plex-style names, matches them to titles and posters, and keeps track of what you've
  watched.
- **Stremio's catalogs and addons.** Browse and search with [Cinemeta](https://v3-cinemeta.strem.io/manifest.json)
  (Stremio's metadata service, no API key needed). Add any [Stremio addon](https://github.com/Stremio/stremio-addon-sdk/blob/master/docs/protocol.md)
  URL as a source.
- **Torrent streaming built in.** An in-process [librqbit](https://github.com/ikatson/rqbit)
  engine streams torrents from their first bytes, with a downloads page.
- **Your other computers.** Watch what's on your Windows PC from your Linux laptop, or the other
  way round.
- **Plays right in the app.** Movies, episodes and streams play inside Rlex, with audio and
  subtitle tracks and full screen. Resume points, Continue watching and watched marks all work.

Inspired by [Ventic](https://github.com/ventic/ventic).

> [!IMPORTANT]
> **Rlex ships with no sources and suggests none.** Cinemeta provides titles and artwork only.
> To find streams, you add the addon URLs yourself under *Settings → Sources*. What a source
> offers, and whether you may play it, is between you and whoever runs it.

## Running

> [!NOTE]
> While this repository is private, the `curl` links below give a 404. Download from the
> [latest release](https://github.com/jagrat7/Rlex-TV/releases/latest) in a signed-in browser, or
> with `gh release download -R jagrat7/Rlex-TV -p 'rlex-linux*'` (`'rlex-windows*'` on Windows).

### Linux

Every release has a build for 64-bit Intel and AMD computers, on X11 or Wayland. To install
the latest, or update to it:

```sh
curl -fL https://github.com/jagrat7/Rlex-TV/releases/latest/download/rlex-linux-x64.tar.gz | tar -xz
rlex-linux-x64/scripts/install-desktop.sh
```

This puts the binary in `~/.local/bin`, the desktop entry in `~/.local/share/applications`,
and the icons into the hicolor theme. It needs:

- glibc 2.39 or newer (Ubuntu 24.04, Debian 13, or anything more recent)
- A Vulkan driver (Mesa is fine, including older Intel)
- libmpv, which plays the video (Arch: `pacman -S mpv`; Debian/Ubuntu: `apt install libmpv2`)

### From source

On Linux, this also needs:

- Recent stable Rust via `rustup` (developed on 1.99)
- `libxkbcommon` and `wayland` development files (Arch: `pacman -S libxkbcommon wayland`;
  Debian/Ubuntu: `apt install libxkbcommon-dev libwayland-dev`)

```sh
cargo run --release                                    # try it
cargo build --release && scripts/install-desktop.sh    # install it
```

### Windows

Every release has a Windows build too. To get the latest:

```powershell
curl.exe -LO https://github.com/jagrat7/Rlex-TV/releases/latest/download/rlex-windows-x64.zip
Expand-Archive rlex-windows-x64.zip
.\rlex-windows-x64\rlex.exe
```

Keep the files next to `rlex.exe` where they are: they play the videos. Data lives in `%APPDATA%\rlex\`, downloads in `%USERPROFILE%\Downloads\Rlex\`.

### Ratings

IMDb scores come with Cinemeta. Rotten Tomatoes and Metacritic come from Wikidata, which
needs no key and covers most well-known films. For what Wikidata lacks (mostly TV shows),
Rlex asks [OMDb](https://www.omdbapi.com/apikey.aspx), which needs a free key. Build one in so
every install has it:

```sh
RLEX_OMDB_KEY=your-key cargo build --release && scripts/install-desktop.sh
```

The key ends up inside the binary, so build in only a free key. Users can set their own under
Settings → Ratings, which replaces the built-in one. Scores are cached for a week and only
fetched for the title on screen, which keeps a free key's 1000 requests a day enough for a
handful of people.

## How playback and progress work

Rlex plays everything itself with [libmpv](https://mpv.io), loaded into its own process: files,
stream URLs, and torrents, which come from `http://127.0.0.1:<port>/torrents/…` (read-only, on
localhost only). libmpv decodes, on the GPU where it can, and draws each picture into memory the
GPU shows it from.
It ignores your own mpv config.

| Key | Does |
| --- | --- |
| Space, K, or a click | Pause and play |
| ← → | Back or forward 10 seconds |
| ↑ ↓, M | Volume, mute |
| F, F11, or a double click | Full screen |
| C, then ↑ ↓ and Enter | Audio and subtitles |
| Esc | Leave full screen, then the player |

Positions are saved every few seconds, and when you leave. A video past 90% counts as watched.
The screen stays on while a video plays.

Full screen is a layer over the whole desktop, so switching to another window or workspace leaves
it. GNOME on Wayland has no such layer: use the desktop's own full-screen shortcut there.

## Your library

Rlex understands the usual layouts:

```
Movies/The.Matrix.1999.1080p.BluRay.x264.mkv
Movies/Inception (2010)/Inception.mkv
TV/Breaking Bad/Season 1/Breaking.Bad.S01E02.720p.mkv
TV/The Wire/Season 2/03 - Hot Shots.mkv
Anime/[Group] Show Name - 03 (1080p).mkv
```

A show can be spread over as many folders and naming styles as you like. Rlex sorts it out in
three steps:

1. **Group.** Files are clustered by title, ignoring punctuation and case, across every library
   folder. A year only splits a group when the files disagree on it (*Doctor Who* 1963 and
   2005). Inside `Show/Season N/`, the show folder names the show, as in Plex.
2. **Match.** Each group is looked up on Cinemeta once, with the best clues any of its files
   offer: a year from one file, the show folder's name, the file's own title. New files in a
   matched group need no lookup, and titles that turn out to be the same (an alias, a
   `Marvel's` prefix) merge under one match.
3. **Deduplicate.** A file reached twice (overlapping folders, symlinks, hardlinks) counts once.
   Separate copies of the same movie or episode are listed as **sources** for that video, best
   first: resolution, then source (Remux, BluRay, WEB-DL, WEBRip, HDTV, DVD), then size. Play
   uses the best one.

Files that match nothing still show up, under the name parsed from the file. Samples are skipped.

## Other computers

One computer shares its library, and the others watch from it:

1. On the computer with the videos, *Settings → Other computers → Start sharing*. Windows may ask
   whether Rlex may use the network: choose *Allow*, or the others can't reach it.
2. On the other one, open *Settings → Other computers*. The first one is listed there by name:
   press *Connect*.
3. The first one asks whether to let it watch, and both show the same number. Press *Allow*.

If it isn't listed, or you're away from home, enter the address and code it shows instead.

Its titles then show up with your own, for as long as Rlex is open and sharing there. Each
computer keeps its own watch history.

To share from Linux with a firewall such as `ufw` on, let the other computers in first:
`sudo ufw allow from 192.168.0.0/16 to any port 7575`.

Both have to reach each other: the same home network, or a VPN such as
[Tailscale](https://tailscale.com). Rlex remembers every address the other computer has, and uses
whichever answers first. Don't open the port (7575) to the internet: videos aren't encrypted
on the way.

While sharing is on, computers on your network can see this one's name. Rlex sends only the library
list and the files in it, and only to computers you allowed or gave a code. A code works once, and removing a computer in Settings shuts it out.

## Sources

A source is a Stremio addon base URL. Paste the `stremio://…` link or the `…/manifest.json`
address; Rlex keeps any configuration in the path. It asks each source for streams the
standard way:

```
GET {source}/stream/movie/{imdbId}.json
GET {source}/stream/series/{imdbId}:{season}:{episode}.json
```

Results from several sources are merged and deduplicated. A stream with an `infoHash` plays
through the torrent engine; a stream with a `url` (for example, from a debrid addon) plays
directly. Addons with catalogs also get rows on the home page.

## Where things are kept

| What | Where |
| --- | --- |
| Settings, sources, other computers, library index, watch history | `~/.local/share/rlex/*.json` |
| Torrent session (resumes on launch) | `~/.local/share/rlex/torrents/` |
| Downloads | `~/Downloads/Rlex/` |

## Code

| Module | Does |
| --- | --- |
| `src/state.rs` | The backend: settings, library, history, sources, ratings and the engine; slow work comes back as futures |
| `src/addons.rs` | Stremio addon protocol client and types; Cinemeta |
| `src/library.rs` | Folder scanning, release-name parsing, Cinemeta matching |
| `src/torrent.rs` | librqbit session and the localhost streaming server |
| `src/player.rs` | Playback with libmpv: commands, status, and pictures for Rune to draw |
| `src/picture.rs` | The video's way from mpv to the screen |
| `src/sharing.rs` | Other computers: who may watch from here, pairing, and listing what they share |
| `src/server.rs` | Sends this library to them |
| `src/awake.rs` | Keeps the screen on while a video plays |
| `src/watch.rs` | Watch history, resume points, Continue watching |
| `src/store.rs` | Data paths and atomic JSON files |
| `src/runtime.rs` | The Tokio runtime |
| `src/ui/` | Rune views: one `App` state, pages as view functions, and `Bg`, which runs work on Tokio and hands the result back to the UI thread |

## Tests

```sh
cargo test                 # unit tests
cargo test -- --ignored    # live checks: Cinemeta, a CC-licensed torrent, libmpv
```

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
(Linux; it uses Sway). `scripts/verify/rlex --help` lists the commands, and
[docs/features](docs/features/README.md) has a recipe for each feature.

## Releasing

`.github/workflows/release.yml` tests, builds and publishes Rlex for both systems:

- **Linux:** a tar.gz with `rlex`, its icons and the install script. It uses the system's libmpv.
- **Windows:** a zip with `rlex.exe` and the libmpv it plays with, from
  [media-kit's builds](https://github.com/media-kit/libmpv-win32-video-cmake) (LGPL), pinned by
  version and hash in the workflow.

There are two ways to start a release, both from `main`:

- **The button.** Actions → Release → Run workflow, then pick `patch`, `minor` or `major`,
  or type an exact version. The workflow writes the new version into `Cargo.toml` and
  `Cargo.lock`, commits `Release vX` to `main`, and tags that commit. Run `git pull` afterwards.

  ```sh
  gh workflow run release.yml                         # patch: 0.2.0 → 0.2.1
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
