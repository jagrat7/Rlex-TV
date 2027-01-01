# Browse and search

Home shows a large featured title over rows of posters. Any poster opens the title's details in
a sheet over the page. Typing anywhere searches.

## Sub-features

- `browse-home` shows the featured title and rows of popular and top rated titles.
- `browse-filters` combines multiple categories and genres across loaded Home catalogs.
- `browse-details` shows a title's scores, story, cast and similar titles.
- `browse-cast` shows who plays whom, with portraits, and searches for a person when pressed.
- `browse-episodes` lists a series by season and marks which episode is next.
- `search-results` finds movies and series by name, in a grid per catalog that fills the window.
- `search-empty` says so when nothing matches.
- `search-leave` returns to the page the user came from.

## How to get to it (user POV)

- **Home** in the top bar, the Rlex logo, or Ctrl+1.
- On Home, the **Type** and **Genre** icon buttons beside the search box each open a panel, which stays
  open while you choose several. Pressing the other button swaps the panels. A button with a
  choice turns orange and keeps its size: Type shows the chosen type's own icon, or layers and a
  count for several, and Genre shows a tag and a count. Their tooltips list the choices. A title must match any
  selected category and any selected genre. Click a choice again to remove it. **All** clears
  categories and **All genres** clears genres. Escape or a click outside closes the panel.
- A poster or **More info** opens details; **Close**, Escape or a click outside closes them.
- The search box, Ctrl+F, Ctrl+K, `/`, or typing with nothing focused.

## Driving it with scripts/verify/rlex

Preconditions: the baseline.

- **Home.** `$R wait "Popular movies"`. `$R shot home` shows artwork, `Play` and `More info`.
- **Filters.** `$R click Type`, `$R click Movies`, `$R click Genre`,
  `$R click Comedy`, `$R key Escape`. Home is headed `Comedy movies` and the buttons are an
  orange film strip and an orange tag with a `1`. Their accessible names are now `Type: Movies` and `Genre: Comedy`; reopen them
  and add **TV Shows** and **Action**. Check that all four choices stay checked and both movies and
  shows appear. Choosing **All** and **All genres** restores Home.
- **Details.** `$R click "More info"`, `$R wait "About"`. The sheet has the title's facts and
  cast. `$R key Escape` closes it.
- **Search by typing.** `$R type "breaking bad"`, `$R wait "Results for “breaking bad”"`. The page
  changes to the results.
- **Episodes.** `$R click "Breaking Bad" --nth 1`, `$R wait "Season 1"`. The first episode, `Pilot`,
  has the tag `Next up`. `$R click Close`.
- **Cast.** Search for and open *Breaking Bad* as above, then `$R wait "Bryan Cranston, Walter White"`.
  The strip is under the episodes. `$R click "Aaron Paul, Jesse Pinkman"` searches for *Aaron Paul*;
  `$R key Escape` returns to the show. With the keyboard, the strip is one Tab stop: Left and Right
  move along it, Home and End go to its ends, and Return or Space searches.
- **Top bar.** On Home, `$R scroll 940` puts posters under the bar. `$R click "My Library"` goes to
  the library, and nothing under the bar lights up or opens.
- **Search again.** `$R key ctrl+f`, `$R type "zzqqxx"`, `$R wait "No results"`.
- **Leave.** `$R key Escape`. Home is back: `$R tree "Popular movies"`.

## Gotchas

- Escape clears the search only while the box has the keyboard. If it doesn't, press Ctrl+F first.
- The **Clear** button in the search box does nothing: it's drawn without a handler
  (`apps/desktop/src/shell/topbar.rs`). That's a bug in Rlex, not in the recipe. Use Escape.
- Anime includes explicit anime types and genres, Kitsu IDs and animation from Japan.
  A source that omits those details can leave titles out of this filter.
- Titles and rankings come from Cinemeta and change daily. Check the rows and the layout, not
  which titles they hold.
- The cast comes from TVmaze (shows) and Wikidata (movies), so it changes too. A title without
  portraits has a **Cast:** line under About instead of the strip.
- The quotes in `Results for “…”` are curly.
