# Sources

Rlex ships with no sources. The user pastes a Stremio addon's address in Settings; its catalogs
then appear on Home and its streams in a title's details.

## Sub-features

- `source-none` leads a user with nothing to play from to Settings.
- `source-add` checks the address, saves the source and confirms it.
- `source-reject` explains what's wrong with a bad address.
- `source-catalog` adds the source's rows to Home.
- `source-stream` lists and plays the source's streams.
- `source-subtitles` lists its subtitles in the player. See [Playback](./playback.md) for the recipe.
- `source-p2p-give-up` stops looking for a P2P stream's peers: on Cancel, when something else is
  played, or after 30 seconds.
- `source-remove` forgets the source.

## How to get to it (user POV)

- **Settings** (the gear, or Ctrl+comma) → **Sources**.
- **Add a source to play** in the details of a title with nothing to play from.

## Driving it with scripts/verify/rlex

Preconditions: the baseline, and `URL` set to the source address `up` printed.

- **Reject.** `$R click Settings`, `$R click Sources`, `$R click "Source address"`, `$R type "ftp://nope"`, `$R click Add`.
  `$R tree "addon URLs start with"` shows the reason, and the list still says `No sources added.`
- **Add.** Empty the field with `$R click "Source address"`, `$R key ctrl+a`, `$R key BackSpace`. Then
  `$R type "$URL"`, `$R key Return`, `$R wait "Added Verify Source"`. `$R data settings.json` has it
  under `addons`.
- **Catalog.** `$R click Home`, `$R wait "Verify Picks"`.
- **Streams.** `$R click "Big Buck Bunny"`, `$R wait "Sources (2)"`, `$R click "Sources (2)"`. The
  streams are listed as `Verify Source`, tagged `Direct`.
- **Play a stream.** `$R click Play --nth 1`, `$R wait "Pause"`. The time counts up:
  `$R tree ":"`. `$R key Escape`, `$R click Close`.
- **Give up on a P2P stream.** `$R click "My Library"`, `$R click Inception`, `$R click "Sources (3)"`.
  Nobody shares the `P2P` one, the fourth `Play`: `$R click Play --nth 4`. It says `Starting…`, and
  `$R wait "Finding peers for"` finds the note in the corner. `$R click Play --nth 2`, a file above it:
  `$R wait Pause`, and the note is gone. `$R key Escape` and start the stream again. `$R key ctrl+3`:
  the note is under `Transfers`. `$R click Cancel`, or leave it and
  `$R wait "Timed out finding peers" --timeout 40`.
- **Remove.** `$R click Settings`, `$R click Sources`, `$R click Remove`, `$R wait "No sources added"`. `addons` in
  `$R data settings.json` is empty.

## Gotchas

- Pressing Add moves the keyboard off the field, and typing then starts a search. Click
  `Source address` again before typing.
- A rejected address stays in the field, so new text is added to the end of it.
- `Added Verify Source` is a toast and goes after a few seconds. The saved file is the lasting proof.
- While the corner note's spinner turns, `tree` can put its `Cancel` up to 35 points too low. Cancel
  from Downloads instead.
- The fixture's P2P stream never plays. One that does needs real peers; the live test in
  `crates/rlex-core/src/p2p/` covers them (`cargo test -p rlex-core -- --ignored`).
