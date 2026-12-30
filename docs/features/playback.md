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
- `play-full` fills the screen, and comes back.
- `play-progress` saves the position while the video plays.
- `play-resume` starts from the saved position, also after Rlex restarts.
- `play-watched` marks a movie or episode watched, and unmarks it, by hand.

## How to get to it (user POV)

- **Play** in a title's details, or on one file under Sources.
- **Play** on a poster, shown while the pointer is over it.
- **Play** on Home's large title.
- **Continue watching** on Home, once something is in progress.
- **Mark watched** in a movie's details, or on an episode's row.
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
  `$R data tracks.json` has `fre` and `off`. Leave, `$R restart`, play another episode and open the
  menu: `French` and `Off` are ticked in `$R shot play-tracks-kept`. A video without French plays its
  own default, and `tracks.json` stays as it was.
- **Resting.** `sleep 4`, `$R tree Seek` finds nothing. `$R point`, and it does.
- **Progress.** `$R data watch.json`. The entry for `S1 E1` has a `position` past 300 and a
  `duration` of 600.
- **Resume.** `$R key Escape`, `$R restart`, `$R click "My Library"`, `$R click "Zorbl Quux"`. The
  button reads `Resume from 5:` and some seconds. `$R click "Resume from" --has --role button`,
  `$R wait "Pause"`, and `$R tree ":"` is at that time or just after. `$R key Escape`.
- **Mark watched.** `$R click Close`, `$R click "Inception"`, `$R click "Mark watched"`. The button
  reads `Watched` and `$R data watch.json` has `"watched": true` for `tt1375666`. Press it again
  and it's `false`.

## Gotchas

- Controls hide three seconds after the last move or key, and then aren't in `tree`. Run
  `$R point` first, or pause: they stay while paused.
- Positions under 30 seconds aren't offered for resuming. Play for longer than that, or seek.
- There's no sound device on the hidden desktop, so sound isn't proven, only the track choice.
- Passing 90% also marks a video watched, and closes nothing. The unit tests in `src/watch.rs`
  cover that.
- `Play` appears several times on most screens. Check `$R tree Play` and choose with `--nth`.
