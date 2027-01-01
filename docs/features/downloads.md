# Downloads

**Settings → Downloads** shows where files are saved, the stream cache, and the P2P transfers
with their progress, speed and peers. Each transfer can be paused or resumed, or removed together
with its files.

## Sub-features

- `downloads-empty` says nothing is downloading.
- `downloads-connecting` names the P2P stream that's looking for peers, with Cancel. It isn't a
  transfer until a peer answers. See [Sources](./sources.md) for the recipe.
- `downloads-list` shows each P2P transfer's progress.
- `downloads-subtitles` saves the subtitle files packed with a video next to it, as checked text.
  Removing the transfer removes those, and no others.
- `downloads-pause` pauses and resumes a transfer, or stops a finished one seeding.
- `downloads-remove` asks before deleting a transfer and its files.

## How to get to it (user POV)

- **Settings** → **Downloads**, or Ctrl+3 to jump there directly.

## Driving it with scripts/verify/rlex

Preconditions: the baseline.

- **Empty list.** `$R key ctrl+3`, `$R tree "Nothing downloading"`.
- **Remove dialog.** `$R snap downloads-remove --scene remove --at 1`. The picture shows
  `Remove this download?` with Cancel and Delete download.

## Gotchas

- `downloads-list`, `downloads-subtitles`, `downloads-pause` and the outcome of `downloads-remove` can't be driven yet:
  the fixtures have no P2P transfer, and one needs real peers. Report them as not verified.
  `cargo test -p rlex-core -- --ignored` streams a CC-licensed file over P2P through the engine,
  without the UI.
- The remove scene names a download that doesn't exist, so its buttons prove nothing.
