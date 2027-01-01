# Library

The user points Rlex at folders of videos. Rlex reads the file names, matches them to titles
and posters, and shows one card per title, however many files it has.

## Sub-features

- `library-add` adds a folder and scans it.
- `library-match` gives a recognised title its poster, year and details.
- `library-unmatched` still shows a title nothing online matches, with its files.
- `library-fix-match` finds a title by hand, keeps files unmatched, or goes back to automatic.
- `library-move` moves a season, one name's files or a single file to another title, or to a season.
- `library-copies` lists copies of one video as sources, best first.
- `library-remove` drops a folder's titles when the folder is removed.
- `library-empty` invites a new user to add a folder.

## How to get to it (user POV)

- **My Library** in the top bar, or Ctrl+2.
- The **New in your library** row on Home.
- **Settings → Library folders**: Add folder, Rescan, Retry unmatched, Remove this folder.

## Driving it with scripts/verify/rlex

Preconditions: the baseline. `library-add` and `library-empty` need `$R up --empty`.

- **See the library.** `$R click "My Library"`. Cards `Inception` (2010) and `Zorbl Quux`
  (2 episodes) show. `$R data library` has four files in `rlex.db`; Inception's have a `matched_id` of
  `tt1375666`, Zorbl Quux's have `null`.
- **Copies.** `$R click "Inception"`, `$R wait "Sources (2)"`, `$R click "Sources (2)"`. The 1080p
  BluRay copy is listed above the 720p WEB-DL one.
- **Unmatched title.** `$R click Close`, `$R click "Zorbl Quux"`. The sheet says the title didn't
  match anything online and lists `S1 E1` and `S1 E2` with their files.
- **Find match.** On *Zorbl Quux*, `$R click "Find match"`, `$R key ctrl+a`,
  `$R type "Kimetsu no Yaiba"`, `$R key Return`. *Demon Slayer: Kimetsu no Yaiba* comes with
  `Also known as "Kimetsu no Yaiba" (TVmaze)`. Press it: the sheet becomes that show, and
  `$R data matches` has the folder. It's still so after `$R restart`.
- **Pick a season.** In the same dialog a series has `Season…`, which lists the show's own seasons.
  Pressing one puts the files there: the sheet opens on it, they say `On disk`, and `match_rules`
  has a `season`. Files numbered from the show's first episode (`- 25`) find their episode.
- **Move some of the files.** `$R click "On disk" --role "page tab"`, then `Move` on a file. The
  dialog starts on `This file`, with `All files` and any other seasons and names beside it. The
  others stay where they were.
- **While a scan runs.** All of this works during `Scanning…`, and holds once it's done.
- **Undo it.** `$R click "On disk" --role "page tab"`, `$R click "Fix match"`. The dialog says what you
  chose. `$R click "Use automatic match"`, `$R wait "Zorbl Quux"`, and `$R data matches` is empty.
- **Remove a folder.** `$R click Close`, `$R click Settings`, `$R click "Remove this folder"`,
  `$R wait "No folders yet"`. `library_folders` in `$R data settings.json` is empty, and
  My Library says `Your library is empty`.
- **Add a folder.** On `$R up --empty`, save this as `pick.json` with the library folder `up`
  printed, then run `$R snap picked --scene library --script pick.json --at mark:end+3`. The
  picture shows both titles.

  ```json
  [{"t": 0.5, "type": "tap", "key": "library-add-empty"},
   {"t": 1, "type": "file-dialog", "path": "/tmp/rlex-verify-.../library"},
   {"t": 2, "type": "mark", "name": "end"}]
  ```

## Gotchas

- Add folder opens the desktop's own file picker, which the hidden desktop can't drive. The
  headless script answers it instead, and headless runs save nothing: `library-add` is proven
  on screen, but not in `settings.json`.
- Files that are hard links of one another count once. Copy a file to make a second copy.
- `up` waits for the scan. After `Rescan`, wait for `Scanning…` to go: `$R wait "Scanning" --gone`.
- The tree can lag behind a sheet that's still sliding in, so a first `click "Find match"` may miss.
  Click it again if the dialog isn't there.
- Without the network nothing matches, and Inception looks like an unmatched title.
- What counts as an episode is in `crates/rlex-core/src/library/describe/tests.rs`, folder by folder.
