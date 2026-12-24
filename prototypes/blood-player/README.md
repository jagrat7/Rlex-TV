# Prototype: Rlex's player in Blood

Throwaway. It answers one question: can [Blood](https://github.com/anomalyco/blood) 0.0.22 play
video on Linux as well as Rlex does today?

```sh
cargo build --release
prototypes/blood-player/build.sh     # downloads Blood into target/blood-player
prototypes/blood-player/bench.py     # about 20 minutes, on a hidden desktop
target/blood-player/blood-player VIDEO
```

Space pauses, ← → skip ten seconds, Esc quits. That's all it does.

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
- **Not tried:** other graphics chips, Windows, real films, sound, HDR, and everything else Rlex does.
