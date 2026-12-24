# Browse and search

Home shows a large featured title over rows of posters. Any poster opens the title's details in
a sheet over the page. Typing anywhere searches.

## Sub-features

- `browse-home` shows the featured title and rows of popular and top rated titles.
- `browse-details` shows a title's scores, story, cast and similar titles.
- `browse-episodes` lists a series by season and marks which episode is next.
- `search-results` finds movies and series by name.
- `search-empty` says so when nothing matches.
- `search-leave` returns to the page the user came from.

## How to get to it (user POV)

- **Home** in the top bar, the Rlex logo, or Ctrl+1.
- A poster or **More info** opens details; **Close**, Escape or a click outside closes them.
- The search box, Ctrl+F, Ctrl+K, `/`, or typing with nothing focused.

## Driving it with scripts/verify/rlex

Preconditions: the baseline.

- **Home.** `$R wait "Popular movies"`. `$R shot home` shows artwork, `Play` and `More info`.
- **Details.** `$R click "More info"`, `$R wait "About"`. The sheet has the title's facts and
  cast. `$R key Escape` closes it.
- **Search by typing.** `$R type "breaking bad"`, `$R wait "Results for “breaking bad”"`. The page
  changes to the results.
- **Episodes.** `$R click "Breaking Bad" --nth 1`, `$R wait "Season 1"`. The first episode, `Pilot`,
  has the tag `Next up`. `$R click Close`.
- **Search again.** `$R key ctrl+f`, `$R type "zzqqxx"`, `$R wait "No results"`.
- **Leave.** `$R key Escape`. Home is back: `$R tree "Popular movies"`.

## Gotchas

- Escape clears the search only while the box has the keyboard. If it doesn't, press Ctrl+F first.
- The **Clear** button in the search box does nothing: it's drawn without a handler
  (`src/ui/topbar.rs`). That's a bug in Rlex, not in the recipe. Use Escape.
- Titles and rankings come from Cinemeta and change daily. Check the rows and the layout, not
  which titles they hold.
- The quotes in `Results for “…”` are curly.
