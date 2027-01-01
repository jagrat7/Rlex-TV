# Browse and search

Home shows a large featured title, then **Continue watching** and **New in your library**, then a
shelf for every catalog. Any poster opens the title's details in a sheet over the page. Typing
anywhere searches.

## Sub-features

- `browse-home` shows the featured title and the popular and top rated titles, two rows to a shelf.
- `browse-filters` combines multiple categories and genres across loaded Home catalogs.
- `browse-details` shows a title's scores, story, cast and similar titles.
- `browse-cast` shows who plays whom, with portraits, and searches for a person when pressed.
- `browse-episodes` lists a series by season and marks which episode is next.
- `browse-episode-ratings` colours a series' episodes by score under the cast, and goes to the one pressed.
- `search-results` finds movies and series by name, in a grid per catalog that fills the window.
- `search-empty` says so when nothing matches.
- `search-leave` returns to the page the user came from.

## How to get to it (user POV)

- **Home** in the top bar, the Rlex logo, or Ctrl+1.
- On Home, the filter button beside the search box shows a type icon and a genre tag, and opens one
  panel with the types above the genres. It stays open while you choose several. Each icon turns
  orange when it has a choice: the first becomes the chosen type's own icon, or layers and a count
  for several, and the tag gets a count. The button keeps its size, and its tooltip lists every
  choice. A title must match any selected category and any selected genre. Click a choice again to
  remove it. **All** clears categories and **All genres** clears genres. Escape or a click outside
  closes the panel.
- Each catalog's two rows scroll sideways together, and the arrows at the edges page both. Titles
  keep their catalog's ranking, from the top down and then across. A list too short to fill most of
  two rows, as with some filters and sources, has one.
- The catalogs are in a new order every launch, and keep it until Rlex closes.
- A poster or **More info** opens details; **Close**, Escape or a click outside closes them.
- The search box, Ctrl+F, Ctrl+K, `/`, or typing with nothing focused.

## Driving it with scripts/verify/rlex

Preconditions: the baseline.

- **Home.** `$R wait "Popular movies"`. `$R shot home` shows artwork, `Play` and `More info`.
  Every catalog shelf has two rows. `$R restart` changes the order of the shelves but not of their
  titles; `$R snap` always has **Popular movies** first.
- **Filters.** `$R click Filters`, `$R click Movies`, `$R click Comedy`, `$R key Escape`. Home shows
  only matching rows, and the button has an orange film strip and an orange tag with a `1`. Its
  accessible name is now `Filters: Movies · Comedy`; reopen it and add **TV Shows** and **Action**.
  Check that all four choices stay checked and both movies and shows appear. Choosing **All** and
  **All genres** restores Home.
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
- **Episode ratings.** Open *Breaking Bad* as above, then `$R wait "Episode ratings"`. The heatmap
  is under the cast. `$R click "S2 E1" --has` picks Season 2 and scrolls up to that episode.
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
