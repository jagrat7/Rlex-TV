# Downloads

Torrents the user has streamed are listed with their progress, speed and peers. Each can be
paused, resumed, or removed with or without its files.

## Sub-features

- `downloads-empty` says nothing is downloading.
- `downloads-list` shows each torrent's progress.
- `downloads-pause` pauses and resumes a torrent.
- `downloads-remove` asks whether to keep or delete the files.

## How to get to it (user POV)

- **Settings** → **Downloads**, or Ctrl+3 to jump there directly.

## Driving it with scripts/verify/rlex

Preconditions: the baseline.

- **Empty list.** `$R key ctrl+3`, `$R tree "Nothing downloading"`.
- **Remove dialog.** `$R snap downloads-remove --scene remove --at 1`. The picture shows
  `Remove this download?` with Cancel, Keep files and Delete files.

## Gotchas

- `downloads-list`, `downloads-pause` and the outcome of `downloads-remove` can't be driven yet:
  the fixtures have no torrent, and one needs real peers. Report them as not verified.
  `cargo test -p rlex-core -- --ignored` streams a CC-licensed torrent through the engine, without the UI.
- The remove scene names a download that doesn't exist, so its buttons prove nothing.
