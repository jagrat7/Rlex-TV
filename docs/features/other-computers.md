# Other computers

The user turns on sharing on the computer that has the videos. It then shows up by name in Rlex on
the others on the same network, where they press Connect, and the first computer asks whether to
allow it. Its titles then show up in the other one's library, and play from there. Away from home,
an address and a code do the same.

## Sub-features

- `share-on` shows an address and a code, and `share-off` stops sharing.
- `share-find` lists the computers that share on this network, and stops listing them.
- `share-ask` lets a computer in once the user of the other one allows it, with a number on both
  screens to tell who's asking. Either side can call it off.
- `share-pair` lets a computer in with the code, once, and explains a wrong one.
- `share-library` lists the other computer's titles and files with this one's.
- `share-play` plays, skips and resumes a file on the other computer.
- `share-offline` says so when the other computer can't be reached, and brings it back later.
- `share-remove` shuts a computer out (where the videos are) or forgets it (where they're watched).

- `share-safe` takes nothing from the other computer but its list of videos and the one that plays,
  even if a virus there answers in Rlex's place. The tests in `crates/rlex-core/src/sharing.rs`, and
  `cargo test -p rlex-player tests::live_tests -- --ignored`, play that part.

## How to get to it (user POV)

- **Settings → Computers.** Shared titles are in **My Library** and on Home.
- Rlex fetches each list at launch. A paired computer running this version signals changes
  after a scan or match correction, even with a sheet open. The request renews every 45 seconds
  without transferring an unchanged library. While browsing, Rlex retries unreachable computers
  and refreshes older versions once a minute.
- Posters and episode rows name the connected computer. A show spanning several computers counts
  each episode once. Expand the episode to see each copy and its location.

## Driving it with scripts/verify/rlex

Preconditions: two instances. `export RLEX_VERIFY=den`, `$R up`; `export RLEX_VERIFY=couch`,
`$R up --empty`. *den* has the videos. Below, `den $R` is short for `RLEX_VERIFY=den $R`.

- **Share.** `den $R click Settings`, `den $R click Computers`,
  `den $R click "Share this library" --role switch`, `den $R tree`. Note the address and the code.
- **Find and ask.** `couch $R click Settings`, `couch $R click Computers`, `couch $R wait "PC den"`, `couch $R click Connect --nth 1`.
  *den* asks "Let ... watch from here?"; `tree` shows the same number on both. `den $R click "Don't allow"`:
  *couch* says so. Connect again, then `couch $R click Cancel`: the question goes on *den*. Connect
  again, `den $R click Allow`, `couch $R wait "Connected, 4 videos"`. Remove it on both before pairing
  with a code.
- **Wrong code.** `couch $R click Settings`, `couch $R click Computers`, `couch $R click "Its address"`, `couch $R type ADDRESS`,
  `couch $R click "Its code"`, `couch $R type wrong`, `couch $R key Return`. It says the code isn't
  right.
- **Pair.** `couch $R click "Its code"`, `couch $R key ctrl+a`, `couch $R type CODE`,
  `couch $R key Return`, `couch $R wait "Connected, 4 videos"`. *den* lists the computer, and shows
  another code.
- **Play.** `couch $R click "My Library"`, `couch $R click "Zorbl Quux"`. The files say `PC den`.
  `couch $R click Play --nth 1`, `couch $R wait Pause`, `couch $R key Right` twice: `couch $R tree ":"`
  goes up by 20 seconds.
- **The other one restarts.** `den $R restart` while it plays. The clock keeps counting.
- **Offline.** `couch $R key Escape`, `couch $R click Settings`, `den $R click "Share this library"
  --role switch`, and wait a minute. `couch $R tree "Can't reach it"` finds it, and the titles are gone
  from **My Library**. Switch sharing back on, and on **My Library** they return within a minute.
- **Remove.** `den $R click "Remove ..."` with the other computer's name. Within a minute, *couch*, on
  **Settings → Computers**, says it's no longer let in.

## Gotchas

- Both instances are on this machine, so this doesn't prove anything about firewalls.
- Finding uses UDP port 7575 whatever port each shares on, so only one instance on a machine can be
  found at a time, and a real Rlex sharing on this network is listed too. Don't connect to it.
- An address from a VPN is only ever offered last. To see that without a VPN, run the instance in a
  network namespace (`unshare -n --map-current-user --keep-caps`) with a dummy `192.168.0.5` and a
  default route through a tun device.
- `up` gives each instance a port of its own; a real install uses 7575 and shows the address
  without it.
- Paired computers get the machine's own name, not the instance's.

## Decoder isolation

Only videos from **Other computers** take this path. The watching process pins the address
that returned the library list. It owns the HTTP connection and bearer key. It accepts only
offsets and reads of at most 256 KiB on that file, checks each range reply and retries a
broken connection from the next byte. It never follows a redirect.

A fresh copy of Rlex starts before normal UI and single-instance setup with a separate
environment. libmpv reads `rlex://video` through its stream callbacks and renders on the CPU.
The UI chooses the dimensions and copies one raw picture from a shared memory object into
a GPU page off the UI thread. The worker has no GPU handle. Subtitles from outside the video come to
it as checked text in a command, so it still opens no file or address. Playback reports have a 64 KiB
limit, with checks on times, track counts, IDs, labels and volume. A watchdog allows up to 180
seconds for the worker to start (failing promptly if it exits), then stops the player after ten
seconds without an answer or 65 seconds without playback progress unless paused. Rlex reports
failure and never retries in the UI process.

- **Linux x86-64** needs `/usr/bin/bwrap`, user namespaces, seccomp with thread synchronization
  and `close_range` with `CLOSE_RANGE_CLOEXEC` (Linux 5.11 or newer). The worker sees only the
  executable, system libraries, fonts and their configuration, and a private audio FIFO.
  Bubblewrap isolates the network, processes and mounts. A syscall allowlist denies sockets,
  exec and process creation while permitting glibc's thread creation. A separate `pacat`
  accepts raw stereo 48 kHz signed 16-bit samples. Check namespace support as the same
  user with `bwrap --unshare-all --ro-bind / / /usr/bin/true`. If the distribution blocks
  it, use the distribution's Bubblewrap policy. Don't disable system security settings.
- **Windows 11 x64** uses a fresh low-privilege AppContainer with no capabilities, a job
  limited to one process and 4 GiB, and process mitigations. Only two pipe clients and the
  frame mapping are inherited. The worker writes fixed-format stereo 48 kHz signed 16-bit PCM
  to a bounded, one-way local named pipe whose security descriptor grants write access only to
  that worker's AppContainer SID (with a Low integrity label). The trusted parent plays that
  PCM through multi-buffered WinMM (`waveOut`) output, dropping queued sound on pause and
  seek, so the worker never opens an audio device. The worker runs the
  installed executable and DLLs. Rlex lets restricted application packages read and run those
  three files, as Windows already does for Program Files; the worker can't change them. If that
  fails, linked videos don't play. Copying them for each video made Defender scan 98 MB every
  time. Normal shutdown removes the worker's profile. A forced exit may leave it behind.

The sandbox doesn't protect against kernel or OS service bugs or denial of service. A
compromised worker can show arbitrary pixels, play sound, report false progress or tracks,
request ranges of the current video, and consume CPU and memory. Windows also gives it
its own disposable profile and access to resources explicitly accessible to restricted
application packages. The parent still handles HTTP and library metadata. No host firewall
rules are changed. See [network precautions](../network.md).

Run the following with libmpv installed (on Windows, put the DLL beside the test executable
as in the release workflow). The probes use fake settings and a marker in a temporary
folder. They first check that every operation succeeds without isolation. Linux checks
socket creation. Windows checks whether a connection can reach a loopback listener,
including the case where Windows denies Winsock initialization itself.

```sh
cargo test -p rlex-player linux::tests::decoder -- --ignored --nocapture    # Linux
cargo test -p rlex-player windows::launch::decoder -- --ignored --nocapture  # Windows
cargo test -p rlex-player tests::live_tests -- --ignored
```
