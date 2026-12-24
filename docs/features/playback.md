# Playback and progress

Play opens the video in the desktop's default player. Rlex follows along, so the title later
offers to resume where it stopped, and counts as watched near the end.

## Sub-features

- `play-local` opens the best copy on this computer.
- `play-progress` saves the position while the video plays.
- `play-resume` starts from the saved position, also after Rlex restarts.
- `play-watched` marks a movie or episode watched, and unmarks it, by hand.

## How to get to it (user POV)

- **Play** in a title's details, or on one file under Sources.
- **Play** on a poster, shown while the pointer is over it.
- **Play** on Home's large title.
- **Continue watching** on Home, once something is in progress.
- **Mark watched** in a movie's details, or on an episode's row.

## Driving it with scripts/verify/rlex

Preconditions: the baseline.

- **Play.** `$R click "My Library"`, `$R click "Zorbl Quux"`, `$R click Play --nth 1`. A test
  pattern plays in the bottom right corner, and `$R player` shows mpv with
  `Zorbl.Quux.S01E01.mkv`.
- **Progress.** Let it play for 45 seconds (`sleep 45`), then `$R data watch.json`. The entry for
  `S1 E1` has a `position` near 45 and a `duration` of 600.
- **Resume.** `$R player --quit`, `$R restart`, `$R click "My Library"`, `$R click "Zorbl Quux"`. The
  button reads `Resume from 0:45`, give or take a few seconds.
  `$R click "Resume from" --has --role button`, then `$R player` shows `--start=` with that
  position. `$R player --quit`.
- **Mark watched.** `$R click Close`, `$R click "Inception"`, `$R click "Mark watched"`. The button
  reads `Watched` and `$R data watch.json` has `"watched": true` for `tt1375666`. Press it again
  and it's `false`.

## Gotchas

- Positions under 30 seconds aren't offered for resuming. Play for longer than that.
- Only mpv is covered here. Players followed over MPRIS (VLC, Celluloid) have a live test
  instead: `cargo test -- --ignored --test-threads 1`, which opens windows on your desktop.
- Passing 90% also marks a video watched. The fixture lasts ten minutes, so the unit tests
  in `src/watch.rs` cover that.
- `Play` appears several times on most screens. Check `$R tree Play` and choose with `--nth`.
