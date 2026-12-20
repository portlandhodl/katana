# Katana: a Bambu Lab X1 Carbon slicer for Linux, written in Rust

**Katana is a native desktop slicer for the Bambu Lab X1 Carbon 3D printer.** Open STL
and 3MF models, slice them with the [OrcaSlicer](https://github.com/OrcaSlicer/OrcaSlicer)
engine, check every layer in 3D, and send the print straight to the printer over your local
network, with no cloud account.

![Katana slicer showing the 3D G-code toolpath preview of a print on the Bambu Lab X1 Carbon build plate](docs/toolpath-preview.png)

## Features

- **Local network printing.** Uploads over FTPS and controls the printer over MQTT. No Bambu
  cloud login, and no Bambu Studio needed.
- **3D G-code preview.** Scrub through the print layer by layer, coloured by walls, infill,
  bridges and supports.
- **25 infill patterns**, including gyroid, honeycomb, cubic and TPMS, each with a picture of
  its real toolpath.
- **Tabs.** Each STL or 3MF file keeps its own settings, view and slice, in one window.
- **AMS support.** See what's loaded and choose the AMS slot to print from.
- **Live view.** Watch the printer's camera beside a 3D model of the print building up, with the
  nozzle's estimated position.
- **Printer status.** Nozzle and bed temperature, layer, progress and time left, with pause,
  resume and stop.
- **OrcaSlicer's own presets** for X1 Carbon quality levels and filaments, such as PLA, PLA+,
  PETG, ABS, ASA and TPU.
- **Small and native.** Rust, egui and OpenGL; no web browser or Electron inside.

| Infill pattern picker | Sending a print to the AMS |
|---|---|
| ![Choosing a gyroid, cubic or honeycomb infill pattern in Katana](docs/infill-patterns.png) | ![Choosing an AMS filament slot before printing on the X1 Carbon](docs/print-dialog.png) |

## Status

Katana is young. Slicing works and is tested, and connecting to a real X1 Carbon works.
**Sending a print and the live view have only been confirmed against a stand-in printer so far.** If your printer
refuses an upload, use **Save sliced file…** and send it from Bambu Studio or OrcaSlicer.

## Install on Linux

You need x86-64 Linux, [Rust](https://rustup.rs), `git`, `curl` and the OpenSSL development
package (`libssl-dev` on Ubuntu and Debian).

    git clone https://github.com/portlandhodl/katana.git
    cd katana
    ./scripts/install.sh

This downloads OrcaSlicer 2.5.4 (about 190 MB), builds Katana and adds it to your application
menu. Keep the folder: the installed app runs from it. To run without installing, use
`./scripts/get-engine.sh` once, then `cargo run --release`.

## Connect a Bambu Lab X1 Carbon

Choose **Set up printer** and enter the IP address and access code from the printer's network
settings. Katana remembers both and connects by itself the next time it opens. Newer firmware
only accepts prints from other apps with LAN Only Mode and Developer Mode turned on.

- The printer must present a certificate issued by Bambu Lab, with the serial number seen at
  setup, before the access code is sent.
- The code is kept in `~/.config/katana/access-code`, readable only by you.
- The printer needs a working microSD card to receive prints.
- Print is offered only if the printer is idle and has a 0.4 mm nozzle. Choosing a slot the
  printer lists as another kind of filament needs an extra confirmation. Katana can't tell
  which build plate is fitted, so it asks.

## Live view and camera

Open **Live** to follow a print. The camera needs two things:

- **LAN Mode Liveview** turned on, on the printer's screen.
- `ffmpeg` installed (`sudo apt install ffmpeg` on Ubuntu and Debian).

The printer doesn't report where its nozzle is. Katana estimates it from the current layer and
the planned speed of each move, and corrects itself at every layer. If the printer reports its
G-code line, Katana follows that instead. The 3D model is shown only for prints sent from this
copy of Katana.

## Keyboard shortcuts

| Keys | Action |
|---|---|
| Ctrl+O | Open models in new tabs |
| Ctrl+W, or middle click | Close a tab |
| Ctrl+Tab, Ctrl+Shift+Tab | Next or previous tab |

Opening a file from the file manager or a terminal adds a tab to the window already open.
Slices started in several tabs run one after another.

## Questions

**Which printers does it support?** Only the Bambu Lab X1 Carbon with a 0.4 mm nozzle.

**Does it need the Bambu cloud?** No. It talks to the printer directly over your network.

**Is it a replacement for Bambu Studio or OrcaSlicer?** For simple single-filament prints, it
can be. It doesn't do multi-colour prints, painting supports or editing models. Slicing is done
by OrcaSlicer, run as a separate program, so toolpaths come from the same engine.

**Does it run on Windows or macOS?** Not at the moment.

## Limits

One filament per print. 3MF files are used at their saved size and angle, and only the first
plate is sliced. If a 3MF holds several objects, they may overlap in the model view; the sliced
preview shows their real positions.

## Development

    cargo test

The slicing test needs the engine; the printer tests need `python3` and `openssl`. To redraw
the infill pictures after an engine update: `cargo test draw_previews -- --ignored`.

---

Katana is an independent project. It is not affiliated with or endorsed by Bambu Lab or
OrcaSlicer, whose names belong to their owners.
