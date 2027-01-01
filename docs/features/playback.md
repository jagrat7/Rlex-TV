# Playback and progress

Play shows the video over the whole window, with controls that go when the mouse rests. Leaving it
returns to where Play was pressed. The title then offers to resume where it stopped, and counts as
watched near the end.

## Sub-features

- `play-local` plays the best copy on this computer.
- `play-controls` pauses, seeks, skips and changes the volume, by mouse and by key.
- `play-tracks` switches the audio and subtitle tracks.
- `play-tracks-kept` plays other videos with the audio language and subtitles last chosen, or with
  subtitles off, also after Rlex restarts.
- `play-sidecar` loads the subtitle files next to a video on this computer that are named after it.
- `play-subtitles-online` adds subtitles to a video that has none in the user's language: those
  packed with a P2P video first, then those online. The track menu lists the others.
- `play-full` fills the screen, over the taskbar on Windows, and comes back.
- `play-hdr` shows HDR10 and HLG videos with their highlights, brought down to an SDR screen's range.
- `play-gpu` draws videos with mpv's own renderer on the graphics card, so they look as they do in mpv
  (`--vo=gpu`). [Linked computers'](other-computers.md#decoder-isolation) are drawn on the processor.
- `play-progress` saves the position while the video plays.
- `play-resume` starts from the saved position, also after Rlex restarts.
- `play-watched` counts a movie or episode as watched once it's past 90%, and ticks a finished
  episode in the list.

## How to get to it (user POV)

- **Play** in a title's details, or on one file under Sources.
- **Play** on a poster, shown while the pointer is over it.
- **Play** on Home's large title.
- **Continue watching** on Home, once something is in progress.
- In the player: the controls, a click (pause), a double click (full screen), and the keys in the
  README.

## Driving it with scripts/verify/rlex

Preconditions: the baseline.

- **Play.** `$R click "My Library"`, `$R click "Zorbl Quux"`, `$R click Play --nth 1`,
  `$R wait "Pause"`. A test pattern with a running clock fills the window under the title
  `Zorbl Quux`.
- **Controls.** `$R click "Pause (Space)"`, then `$R tree "Play (Space)"`. `$R click Seek` goes to the
  middle: `$R tree ":"` reads about `5:00`, and `10:00`. `$R key Right` adds ten seconds.
- **Tracks.** `$R click "Audio and subtitles (C)"`, `$R click English --role "radio menu item" --nth 2`,
  `$R key Escape`. `$R shot play-tracks` shows `Fixture subtitle` on the picture.
- **Full screen.** `$R key space`, `$R key f`, `$R tree "Leave full screen"`. A second frame,
  `rlex-player`, is in `$R tree`. By key: `$R key c`, `$R key Down` three times, `$R key Return` turns
  subtitles off. `$R key Escape` closes the menu, and a second one leaves: `$R tree "Full screen (F)"`.
- **Tracks kept.** With subtitles off, open the menu, `$R click French --role "radio menu item"`, and
  `$R data tracks` has `fre` and `off`. Leave, `$R restart`, play another episode and open the
  menu: `French` and `Off` are ticked in `$R shot play-tracks-kept`. A video without French plays its
  own default, and `track_choices` stays as it was.
- **Sidecar.** Write an `.srt` next to a library video, with the same name but for the extension, and
  play it: the menu lists it with the video's own, and the file is still there after.
- **Online subtitles.** Add Verify Source ([Sources](./sources.md)), open *Big Buck Bunny*,
  `$R click "Sources (2)"`, `$R click Play --nth 3`. Once it plays, `$R shot play-subtitles-online`
  shows `Online fixture subtitle` on the picture with nothing pressed. `$R key c`: it's a ticked track,
  and `French · Verify.bare.fre` is under `Online`. `$R click "French · Verify.bare.fre"` switches
  to it. `German · Not.subtitles.ger` says why it can't be used, and French stays. With subtitles `Off`, play it
  again: none are added, and the menu still lists them.
- **Online subtitles off.** `$R key Escape`, Settings → Playback, `$R click "Find subtitles online"`. The
  menu then has no `Online`, and `no_online_subtitles` in `$R data settings.json` is `true`.
- **HDR.** Before `up`, or followed by `restart`, copy `assets/test/hdr.mkv` over a video in the library
  folder and play it: six grey bars, of 10, 50, 100, 203, 400 and 1,000 cd/m², each brighter than the
  one before. If the last four are the same white, the highlights are lost.
- **Resting.** `sleep 4`, `$R tree Seek` finds nothing. `$R point`, and it does.
- **Progress.** `$R data watch`. The entry for `S1 E1` has a `position` past 300 and a
  `duration` of 600.
- **Resume.** `$R key Escape`, `$R restart`, `$R click "My Library"`, `$R click "Zorbl Quux"`. The
  button reads `Resume from 5:` and some seconds. `$R click "Resume from" --has --role button`,
  `$R wait "Pause"`, and `$R tree ":"` is at that time or just after. `$R key Escape`.
- **Watched.** Play `S1 E1`, `$R click Seek`, then `$R key Right` 25 times, which is past 90%.
  `$R key Escape`. `$R data watch` has `watched: 1` for it, and `$R tree Watched` finds the
  tick on its row. There's nothing to press to set or clear it.

## Gotchas

- Controls hide three seconds after the last move or key, and then aren't in `tree`. Run
  `$R point` first, or pause: they stay while paused.
- Positions under 30 seconds aren't offered for resuming. Play for longer than that, or seek.
- Stremio's real addon is asked too, so more than the fixture's subtitles can be listed.
- There's no sound device on the hidden desktop, so sound isn't proven, only the track choice.
- Passing 90% closes nothing. The unit tests in `crates/rlex-core/src/watch.rs` cover the threshold.
- `Play` appears several times on most screens. Check `$R tree Play` and choose with `--nth`.

## When a video stutters

Start Rlex with `RUST_LOG=warn,rlex=debug`. Every ten seconds of playback adds a line to its log, for
videos on this computer and streams (not for linked ones, which play in a process of their own):

```text
playback: hevc 3840x2160 23.976 fps, pq, decoder d3d11va; drawn on the graphics card at 2560x1440: 240, not shown: 0, window drawn: 250; since the start, late: 2, not decoded: 0
```

- `drawn` is about ten times the frame rate when all is well.
- `late` grows when decoding and drawing take too long: a slow or busy CPU or graphics card. If it
  keeps growing, Rlex switches to mpv's `fast` profile for that video, and the log says so. `decoder no` means the
  graphics card isn't decoding.
- `not shown` grows when the window doesn't keep up with the pictures: a slow or busy graphics card.
- `pq` and `hlg` are HDR.
- `drawn on the processor` means mpv's renderer couldn't use the graphics card. The log says why when
  the video starts. A computer without one always does this, as many virtual machines do.

`RLEX_VIDEO=cpu` draws on the processor even so, for a graphics driver that gets it wrong.
`RLEX_VIDEO=gpu` uses the graphics card's renderer even where the processor only pretends to be one.

On Windows, in PowerShell, with Rlex closed:

```powershell
$env:RUST_LOG = 'warn,rlex=debug'
Start-Process "$env:LOCALAPPDATA\Programs\Rlex\rlex.exe" -RedirectStandardError "$env:USERPROFILE\Desktop\rlex.log"
```
