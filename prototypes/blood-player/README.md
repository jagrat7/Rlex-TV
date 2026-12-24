# Prototype: Rlex's player in Blood

Throwaway. It answers one question: can [Blood](https://github.com/anomalyco/blood) 0.0.22 play
video on Linux and Windows as well as Rlex does today?

```sh
cargo build --release
prototypes/blood-player/build.sh     # downloads Blood into target/blood-player
prototypes/blood-player/bench.py     # about 20 minutes, on a hidden desktop
prototypes/blood-player/check.py wayland   # does every control work? Also x11 and windows
target/blood-player/blood-player VIDEO
```

On Windows, build with `build.ps1`. Space pauses, ← → skip ten seconds, F fills the screen, Esc
quits. That's all it does.

## Answer

Yes, and at 4K it's smoother. Medians of three runs, a 60 fps test clip filling the window, on an
Intel UHD 630 (i7-8750H):

| | Rlex, 1080p | Blood, 1080p | Rlex, 4K | Blood, 4K |
| --- | --- | --- | --- | --- |
| Frames shown a second | 61 | 61 | 35 | 53 |
| Frames that came over 25 ms after the last | 0.2% | 0% | 84% | 0.6% |
| Graphics chip in use | 57% | 19% | 88% | 38% |
| CPU (100% is one core) | 118% | 110% | 566% | 592% |
| Memory | 374 MB | 301 MB | 772 MB | 538 MB |

- **The gain is in how frames are drawn.** Both use the same libmpv set-up, and Rlex decodes 57
  frames a second at 4K but shows 35. Rune's video drawing takes over twice the graphics chip's
  time. Its per-pixel colour conversion and clipping are the likely cause, not proven. Sending
  frames to the chip in smaller pieces didn't help.
- **Memory isn't like for like.** Rlex is a whole app: it uses 119 MB (1080p) or 223 MB (4K)
  before a video plays. The Blood window only plays a video.
- **Blood 0.0.22 can't build its own `ui` library on Linux from an ordinary project.** `build.sh`
  works around it by building inside Blood's repository.
- **It depends on the graphics chip.** On an NVIDIA Quadro P3200 both show all 60 frames at 4K. On a
  real film (Big Buck Bunny, 4K 60 fps) the Intel chip gives 32 for Rlex and 51 for Blood. One run
  each.

## Does it work?

`check.py` drives the real window: picture, pause, skip, resize, full screen, quitting, the end of
a video, and a broken file. `.github/workflows/blood-prototype.yml` runs it on clean machines.

| | Result |
| --- | --- |
| Arch, Wayland, Intel and NVIDIA | All pass |
| Ubuntu 24.04, X11, no graphics chip | All pass, sound included |
| Windows Server 2025, no graphics chip | All pass; there's no sound device to check |

**What would block a rewrite: Blood can't reach Cinemeta**, where Rlex gets its titles and catalogs.
Cinemeta only accepts TLS 1.2 and Blood only speaks 1.3 (`fetch/` shows it). OMDb, Wikidata and the
poster server work. Getting round it means calling a C library such as libcurl.

**Not tried:** speed on Windows, sound on Windows, HDR, and everything else Rlex does.
