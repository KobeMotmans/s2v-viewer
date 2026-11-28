# S2V Viewer

A VST3 plugin that puts a MuseScore score in your DAW and scrolls it along with
the transport. Useful when you're recording along to a score, or when your
project only has some of the parts: the plugin can show the full score and play
the parts you don't have.

The plugin is one file, `S2V Viewer.vst3`. No Python, no separate scripts, no
toolchain on the user's machine.

Tested with Waveform 13 on Windows x64.

## Features

- The score as one continuous strip: pages stacked, empty page margins trimmed,
  so there's no gap at a page turn.
- Cursor follows play, pause, seek and loop.
- Per part: **show** (on screen) and **sound** (in the export/MIDI).
- **Plugin audio**: plays the parts your project doesn't have, with a volume
  control. The MIDI is rendered offline once, so it stays in sync after seeking
  and looping.
- Several scores in one plugin, switchable with automation.
- A start point per score, for a score that doesn't begin at bar 1 of the
  timeline.
- Resizable window (minimum 480×320).

## Requirements

| | |
|---|---|
| OS | Windows x64 |
| Host | any VST3 host (tested with Waveform 13) |
| Renderer | MuseScore 3 or 4 |
| Sound | a `.sf3`/`.sf2` soundfont, only for plugin audio |

MuseScore and the soundfont are not bundled: the plugin uses the ones on your
system. It looks for them itself; see [MuseScore and soundfont](#museoscore-and-soundfont).

## Install

Copy `S2V Viewer.vst3` into the shared VST3 folder (administrator rights
needed):

```
C:\Program Files\Common Files\VST3\S2V Viewer.vst3
```

The binary inside the bundle must have the same name as the bundle
(`Contents/x86_64-win/S2V Viewer.vst3`). Hosts scan that folder at startup, so
restart your DAW after installing.

The release zip also contains `s2v_export.exe`, a command-line version of the
exporter (see [Exporting without a host](#exporting-without-a-host)).

## Usage

1. **Score kiezen...** and pick an `.mscz` or `.mscx` file. It is added to the
   list and exported.
2. Tick per part what should be shown and what the plugin may play.
3. **Apply** exports again. If nothing changed it skips the work ("Already up to
   date"); **Export again** forces it.

First export takes a few seconds per page, because MuseScore renders it.

### MuseScore and soundfont

At the bottom of the window are two rows, MuseScore and Soundfont. They show
which file is being used, or "not found" in red.

- **Zoeken** searches again.
- **Kiezen...** lets you point at `MuseScore4.exe`, `MuseScore3.exe` or an
  `.sf3`/`.sf2` yourself. The choice is remembered in `ui.json`.
- **auto** clears the choice and goes back to searching.

The automatic search covers the normal install folders, the user's
`Apps`/`Downloads`/`Documents` folders (for portable builds) and `PATH`. For the
soundfont it also looks in `sound/` and `share/sound/` next to the found
MuseScore, so a portable MuseScore brings its own. `S2V_MUSESCORE` and
`S2V_SOUNDFONT` still work as overrides.

A MuseScore 3 file is rendered with MuseScore 3 when it's available; MuseScore 4
is used for 4.x files, and converts a 3.x file if version 3 is missing.

### Several scores and automation

Scores you pick are kept in a list on the left; click one to activate it. Each
score has its own part switches, start point and export folder
(`%LOCALAPPDATA%\ScoreToVideo\s\<hash>\`), so switching doesn't re-export.

The list number is the value of the **actieve score** parameter (0 = first).
An automation lane on that parameter switches scores from the host.

### Start point per score

If a score starts at bar 60 of your project:

1. Put the playhead on that bar.
2. Press **here** next to **start**.

Bar 1 of the score then lands on that bar line, and the cursor, the visible bar
and the plugin audio all shift with it. You can also type the value in seconds,
or reset it to the timeline start with **0**.

## Exporting without a host

`s2v_export.exe` runs the same export code:

```
s2v_export "H:\music\score.mscz"
s2v_export score.mscz --hide 4,5 --mute 4 --out "D:\out"
s2v_export score.mscz --dpi 300 --force
```

## Where things end up

```
%LOCALAPPDATA%\ScoreToVideo\
    ui.json                  scores, part switches, start points, volume, chosen MuseScore/soundfont
    log.txt                  what the export did (rotates at 512 kB to log.1.txt)
    s\<hash>\viewer.json     pages, measure boxes, times, parts
    s\<hash>\page-N.png      rendered pages
    s\<hash>\score.mid       MIDI of the working copy
```

Every export writes to the log: which score, which parts, which MuseScore, each
command with its exit code and duration, and the outcome. A failure is one line
`EXPORT FAILED: ...`; MuseScore sometimes exits with code 1 while the output is
fine, which the log notes but doesn't treat as an error.

## Build

Needs Rust and, for the gnu toolchain on Windows, `dlltool.exe` + `as.exe` in
`C:\s2vbin` (see `plugin/NOTES.txt`).

```
./plugin/build.sh
```

That builds the plugin and `s2v_export.exe` and installs the bundle into
`C:\Program Files\Common Files\VST3\S2V Viewer.vst3`. It also removes the
per-user copy that older builds made.

A GitHub Actions workflow builds the same bundle on every push and attaches a zip
to the release when you push a tag like `v0.9.0`.

## Layout

| file | contents |
|---|---|
| `plugin/src/lib.rs` | the plugin: transport, drawing the strip, part switches, audio, window |
| `plugin/src/export.rs` | the export: mscz in/out, parts, working copy, measure positions, MIDI channels, manifest, log |
| `plugin/src/bin/s2v_export.rs` | command-line exporter |

Only the notation image, the measure positions and the MIDI come from MuseScore;
everything else happens in Rust. The export runs in its own `%TEMP%` folder and
always cleans it up. `plugin/NOTES.txt` has the more detailed notes.

## Limits

- Inside a bar the cursor moves evenly across the bar width; MuseScore provides a
  start time per bar, not note positions.
- The view shows the page image as MuseScore rendered it.
- MuseScore has to be installed to export. Playing without it would need the
  export shipped as a package; that isn't built.

## License

GPL-3.0-or-later, see [LICENSE](LICENSE). The VST3 layer (`vst3-sys`, via
nih-plug) is GPLv3, so the plugin has to be too.

It's meant to be free: please don't sell it, and keep the name and author
("S2V Viewer by John Ruler") when you pass it on.
