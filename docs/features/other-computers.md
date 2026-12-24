# Other computers

The user turns on sharing on the computer that has the videos, and types the address and code it
shows into Rlex on another one. The first one's titles then show up in the second one's library, and
play from there.

## Sub-features

- `share-on` shows an address and a code, and `share-off` stops sharing.
- `share-pair` lets a computer in with the code, once, and explains a wrong one.
- `share-library` lists the other computer's titles and files with this one's.
- `share-play` plays, skips and resumes a file on the other computer.
- `share-offline` says so when the other computer can't be reached, and brings it back later.
- `share-remove` shuts a computer out (where the videos are) or forgets it (where they're watched).

## How to get to it (user POV)

- **Settings → Other computers.** Shared titles are in **My Library** and on Home.

## Driving it with scripts/verify/rlex

Preconditions: two instances. `export RLEX_VERIFY=den`, `$R up`; `export RLEX_VERIFY=couch`,
`$R up --empty`. *den* has the videos. Below, `den $R` is short for `RLEX_VERIFY=den $R`.

- **Share.** `den $R click Settings`, `den $R click "Start sharing"`, `den $R tree`. Note the address
  and the code.
- **Wrong code.** `couch $R click Settings`, `couch $R click "Its address"`, `couch $R type ADDRESS`,
  `couch $R click "Its code"`, `couch $R type wrong`, `couch $R click Connect`. It says the code isn't
  right.
- **Pair.** `couch $R click "Its code"`, `couch $R key ctrl+a`, `couch $R type CODE`,
  `couch $R key Return`, `couch $R wait "Connected, 4 videos"`. *den* lists the computer, and shows
  another code.
- **Play.** `couch $R click "My Library"`, `couch $R click "Zorbl Quux"`. The files say `PC den`.
  `couch $R click Play --nth 1`, `couch $R wait Pause`, `couch $R key Right` twice: `couch $R tree ":"`
  goes up by 20 seconds.
- **The other one restarts.** `den $R restart` while it plays. The clock keeps counting.
- **Offline.** `couch $R key Escape`, `den $R click "Stop sharing"`, and wait a minute.
  `couch $R tree "Can't reach it"` in Settings, and the titles are gone. After `Start sharing`, they
  return within a minute.
- **Remove.** `den $R click "Remove ..."` with the other computer's name. Within a minute, *couch* says
  it's no longer let in.

## Gotchas

- Both instances are on this machine, so this doesn't prove anything about firewalls.
- `up` gives each instance a port of its own; a real install uses 7575 and shows the address
  without it.
- Paired computers get the machine's own name, not the instance's.
