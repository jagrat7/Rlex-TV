# Rlex verification map

What Rlex does for its user, and how to prove each part still works. Read this first, then the
file for the feature you changed. The commands are `scripts/verify/rlex`; the
[verify-rlex skill](../../.agents/skills/verify-rlex/SKILL.md) explains them.

## Baseline preconditions

- Run from the repo root with `R=scripts/verify/rlex`.
- `$R up` has printed `ready:` and `$R doctor` passes.
- The library holds *Inception* in two copies (matched online) and two episodes of
  *Zorbl Quux* (an invented show, so it matches nothing).
- No source is added. `up` prints the address of a local one, **Verify Source**, which offers
  one catalog (*Verify Picks*), and for *Big Buck Bunny* two streams, the second without subtitles,
  and three subtitle files, the German one of which is really a web page.
- The network is up: titles, posters and search come from Cinemeta.

## Driving conventions

- Start each recipe from the baseline, on Home, unless it says otherwise.
- Quoted names are exact. If one isn't found, look at `$R tree` before changing the recipe.
- Never drive an instance you didn't start.

## Proof and skip reporting

- Capture the action and the state after it: `$R shot <feature>-<step>`.
- For anything saved, add a second view: `$R data <file>`, or the screen after `$R restart`.
- Name the entry point you used. One entry point doesn't prove the others.
- Report what you couldn't reach, with the command you tried and what was missing.

## Feature entry contract

Each file has a title, one paragraph on what the user sees, then four sections in this order:
`Sub-features`, `How to get to it (user POV)`, `Driving it with scripts/verify/rlex`, `Gotchas`.

## Features

- [Library](./library.md): folders, scanning, matching, copies of one video.
- [Playback and progress](./playback.md): the player, its controls, resume, watched marks.
- [Browse and search](./browse-and-search.md): Home, title details, search.
- [Other computers](./other-computers.md): sharing a library, and watching from another one.
- [Sources](./sources.md): adding a Stremio addon, its catalogs and streams.
- [Downloads](./downloads.md): the P2P transfers and removing a download.
- [Installing on Windows](./windows-install.md): the setup program, shortcuts, upgrading, uninstalling.
