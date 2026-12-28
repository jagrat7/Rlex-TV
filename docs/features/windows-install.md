# Installing on Windows

The user downloads a setup program, runs it, and finds Rlex in the Start Menu with its own icon.
Running a newer one updates it. It uninstalls from Windows' settings.

## Sub-features

- `install` needs no administrator, and puts Rlex and the libraries it plays with in
  `%LOCALAPPDATA%\Programs\Rlex`.
- `shortcuts` are in the Start Menu, and on the desktop if the user ticks that.
- `open` shows one window, with Rlex's icon and no console.
- `upgrade` closes an open Rlex, replaces it, and keeps settings and history.
- `uninstall` removes all but settings and history.

## How to get to it (user POV)

- **`rlex-windows-x64-setup.exe`** from the latest release. The zip runs without installing.
- **Settings → Apps → Installed apps → Rlex** to uninstall.

## Driving it with scripts/verify/rlex.ps1

Preconditions: a Windows computer without Rlex, and two installers of different versions (the
skill says how to build them).

- **Everything at once.** `scripts\verify\installer.ps1 -Setup NEW.exe -Older OLD.exe` ends in
  `All good`. Look at `opened.png` in its evidence: one window, an icon in its title bar and on the
  taskbar, no console.
- **By hand.** Run the setup program without options and go through its pages. No administrator
  question appears.
- **Playback.** After installing, `rlex.ps1 up`, `click "My Library"`, `click "Zorbl Quux"`,
  `click Play -Nth 1`, `wait Pause`, `shot playing`. This proves that `rlex.exe` finds
  `libmpv-2.dll`.

## Gotchas

- The setup program isn't signed, so Windows warns about one downloaded with a browser. One copied
  to the computer another way isn't checked: that proves nothing about the warning.
- The uninstaller finishes in the background: wait for the folder to go.
