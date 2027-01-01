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
- **Peer-to-peer (P2P) streaming built in.** An in-process [librqbit](https://github.com/ikatson/rqbit)
  engine streams P2P video from its first bytes, with download controls in Settings.
- **Your other computers.** Watch what's on your Windows PC from your Linux laptop, or the other
  way round.
- **Plays right in the app.** Movies, episodes and streams play inside Rlex, with audio and
  subtitle tracks and full screen. Your audio language and subtitle choice carry over to the next
  video, and missing subtitles are found online. Resume points, Continue watching and watched marks all work.

Inspired by [Ventic](https://github.com/ventic/ventic).

> [!IMPORTANT]
> **Rlex ships with no sources and suggests none.** Cinemeta provides titles and artwork only.
> To find streams, you add the addon URLs yourself under *Settings → Sources*. What a source
> offers, and whether you may play it, is between you and whoever runs it.

## Download and install

Download the latest build from the [Releases page](https://github.com/jagrat7/Rlex-TV/releases/latest).
There are builds for 64-bit Windows, Linux and Apple Silicon Macs.

### macOS (Apple Silicon)

Install [Homebrew](https://brew.sh/) and run `brew install mpv` for video playback. Unzip
[`rlex-macos-arm64.zip`](https://github.com/jagrat7/Rlex-TV/releases/latest/download/rlex-macos-arm64.zip)
and move **Rlex.app** into Applications. The app is ad-hoc signed and has no Apple notarization,
so macOS may ask you to approve it in System Settings → Privacy & Security.
Playback from another computer is disabled on macOS because decoder isolation is unavailable.

### Linux

Every release has a build for 64-bit Intel and AMD computers, on X11 or Wayland. The command
below downloads the latest release, extracts it, and installs Rlex for your user:

```sh
tmp=$(mktemp -d)
curl -fL https://github.com/jagrat7/Rlex-TV/releases/latest/download/rlex-linux-x64.tar.gz \
  -o "$tmp/rlex-linux-x64.tar.gz"
tar -xzf "$tmp/rlex-linux-x64.tar.gz" -C "$tmp"
"$tmp/rlex-linux-x64/scripts/install-desktop.sh"
rm -rf "$tmp"
```

This puts the binary in `~/.local/bin`, the desktop entry in `~/.local/share/applications`,
and the icons into the hicolor theme. It needs:

- glibc 2.39 or newer (Ubuntu 24.04, Debian 13, or anything more recent)
- A Vulkan driver (Mesa is fine, including older Intel)
- libmpv, which plays the video (Arch: `pacman -S mpv`; Debian/Ubuntu: `apt install libmpv2`)
- To **watch from another computer**, Bubblewrap and `pacat` (Arch: `pacman -S bubblewrap libpulse`,
  Debian/Ubuntu: `apt install bubblewrap pulseaudio-utils`), with PulseAudio or PipeWire's
  PulseAudio service. Your system must allow Bubblewrap to create user namespaces.

### Windows

Download and run
[`rlex-windows-x64-setup.exe`](https://github.com/jagrat7/Rlex-TV/releases/latest/download/rlex-windows-x64-setup.exe).
It installs Rlex for your user, without an administrator, and adds it to the Start Menu. To
update, run the newest one over it.

- **"Windows protected your PC":** the installer isn't signed, so Windows asks the first time.
  Choose *More info → Run anyway*.
- **Firewall:** Windows asks about it when you first share your library. Allow private networks,
  or other computers can't connect.
- **Uninstall:** from *Settings → Apps → Installed apps*. Your settings and history stay in
  `%APPDATA%\rlex\`; delete that folder too if you don't want them.

To run Rlex without installing it, unzip
[`rlex-windows-x64.zip`](https://github.com/jagrat7/Rlex-TV/releases/latest/download/rlex-windows-x64.zip)
and open `rlex.exe`. Keep the files next to it: they play the videos.

Rlex stores settings in `%APPDATA%\rlex\` and downloads in `%USERPROFILE%\Downloads\Rlex\`.

### Cast

A title's cast, with their characters and portraits, comes from [TVmaze](https://www.tvmaze.com)
for shows ([CC BY-SA](https://creativecommons.org/licenses/by-sa/4.0/)) and from
[Wikidata](https://www.wikidata.org) for movies, with photos from
[Wikimedia Commons](https://commons.wikimedia.org). Neither needs a key. When they have no
portraits, Rlex lists the names instead. Press someone to search for what else they're in.

### Ratings

IMDb scores come with Cinemeta. Rotten Tomatoes and Metacritic come from Wikidata, which
needs no key and covers most well-known films. For what Wikidata lacks (mostly TV shows),
Rlex asks [OMDb](https://www.omdbapi.com/apikey.aspx), which needs a free key. Users can set their own key under Settings → Ratings. Scores are cached for a week and only
fetched for the title on screen, which keeps a free key's 1000 requests a day enough for a
handful of people.

Episode scores come from TVmaze, else from OMDb with your own key, else from Cinemeta. A show
uses one of them throughout.

## How playback and progress work

Rlex plays local files, stream URLs and P2P streams with [libmpv](https://mpv.io) inside
the app. P2P video comes from `http://127.0.0.1:<port>/…` (read-only, on
localhost only). For these, libmpv decodes on the GPU where it can and draws each picture
into memory the GPU shows it from. Videos from **Other computers** use a separate process
and software decoding. Both paths ignore your own mpv config.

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

### Subtitles

Rlex uses the subtitles in the video, then files next to it with its name (`Film.srt`, `Film.en.srt`,
also `.ass`, `.ssa` and `.vtt`), then those packed with a P2P video. If none are in the language you last
chose, or the video has none at all, it looks online and adds the best match while the video plays. Press
C to pick others. Turn subtitles off, and none are added.

Online ones come from Stremio's free OpenSubtitles addon, which needs no key, and from your sources that
offer subtitles. To find more, add your own [SubDL](https://subdl.com) or
[OpenSubtitles](https://www.opensubtitles.com) key under *Settings → Playback*. These services see your
IP address and the title's IMDb number. The switch there stops Rlex from asking any of them.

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
2. **Match.** Each name is looked up on Cinemeta once, and for shows on TVmaze, which knows
   other names such as an anime's Japanese one. The name has to be the title's own: a spin-off
   in another show's folder doesn't become that show. New files with a matched name need no
   lookup.
3. **Deduplicate.** A file reached twice (overlapping folders, symlinks, hardlinks) counts once.
   Separate copies of the same movie or episode are listed as **sources** for that video, best
   first: resolution, then source (Remux, BluRay, WEB-DL, WEBRip, HDTV, DVD), then size. Play
   uses the best one.

Files that match nothing still show up, under the name parsed from the file. **Find match** in
their details picks a title by hand, and **Fix match** corrects one. Rlex remembers the choice for
that folder, so new episodes follow it. **Use automatic match** takes it back. Samples are skipped.

A series in that list has a **Season…** button, to say which season the files are. Under **On disk**,
each file has a **Move** button, for when only some of a title's files belong elsewhere. Episodes
numbered from the show's first (`- 25`) are found in their season.

## Other computers

[Protect the watching PC if the other computer might be infected](docs/network.md).

One computer shares its library, and the others watch from it:

1. On the computer with the videos, open *Settings → Computers* and turn on *Share this library*.
   Windows may ask whether Rlex may use the network: choose *Allow*, or the others can't reach it.
2. On the other one, open *Settings → Computers*. The first one is listed there by name:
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

Leave *Share this library* off on the PC you watch on. Rlex reads the list of videos and streams
the one you play. It refuses redirects, playlists, artwork and embedded fonts from that
computer. It doesn't save the video. A separate, sandboxed player gets the video bytes
without the address or access key. If the sandbox can't start, the video won't play.
Software decoding can make 4K harder to play on slower CPUs.

This limits the damage a malicious video could do. The other computer can still send
misleading titles, pictures and sound, or waste resources. Your network, operating system,
local files and addon streams are outside this protection. Keep Rlex and your system updated.
See [how to block incoming connections](docs/network.md).

## Sources

A source is a Stremio addon base URL. Paste the `stremio://…` link or the `…/manifest.json`
address; Rlex keeps any configuration in the path. It asks each source for streams the
standard way:

```
GET {source}/stream/movie/{imdbId}.json
GET {source}/stream/series/{imdbId}:{season}:{episode}.json
GET {source}/subtitles/…    (the same, if its manifest lists subtitles)
```

Results from several sources are merged and deduplicated. A stream with an `infoHash` plays
through the P2P engine; a stream with a `url` (for example, from a debrid addon) plays
directly. Addons with catalogs also get rows on the home page.

What a source sends may not be what it says. Rlex checks that a P2P file starts as a video before
playing it, and only ever saves videos, and the text of subtitles, under the names a P2P source gives.
A subtitle file, packed or online, has to be subtitles from its first line on: programs, archives, web
pages and scripts are refused whatever they're called, and the player gets the checked text, never an
address. An `.ass` file keeps the fonts it carries, if they start and are named as fonts; anything else
packed in it is left out. Rlex never replaces or deletes a file it didn't make. A stream can't send the
player to other addresses, except an HLS one (a `.m3u8` address), which can only lead to other web
addresses.

## Stream cache

In **Settings → Downloads**, turn on **Stream cache**. Its size limit is a whole number
of GB (10 by default); press Enter or **Save** after changing it. Rlex reuses verified
pieces when you play the same P2P file again, including after a restart. Direct URLs and library files bypass the cache.
Existing downloads stay in place.

**Pin stream** in the player or **Pin** under Settings → Downloads keeps that file’s cached pieces
outside the limit. Pinning a partial stream preserves what you have. It doesn't
download the rest. **Unpin** makes pieces eligible for eviction again.

Rlex trims the least recently played files first, starting with their oldest pieces.
An active P2P stream can temporarily exceed the limit. Once playback ends, even a
large file can keep its newest pieces. Disabling the cache preserves its contents
and sends future P2P streams to Downloads.

## Where things are kept

| What | Where |
| --- | --- |
| Settings, sources, other computers | `~/.local/share/rlex/settings.json`, `sharing.json` |
| Library index, match rules, watch history, track preferences, ratings caches | `~/.local/share/rlex/rlex.db` |
| P2P session (resumes on launch) | `~/.local/share/rlex/p2p/` |
| Stream cache and pins | `~/.local/share/rlex/stream-cache/` |
| Downloads | `~/Downloads/Rlex/` |

For building from source, testing, and publishing releases, see
[Development](docs/development.md).
