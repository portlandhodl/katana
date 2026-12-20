# Katana

A small local web app, written in Rust, for slicing models for a Bambu Lab X1 Carbon.
It provides the interface and G-code preview; slicing is done by
[OrcaSlicer](https://github.com/OrcaSlicer/OrcaSlicer), run as a separate program.

## Status

- Working: slicing STL and 3MF files with OrcaSlicer 2.5.4, warnings, layer preview, download.
- Not built: sending prints to the printer.
- No output has been test-printed yet. Check a sliced file in OrcaSlicer or Bambu Studio
  before printing it.
- The sliced file's printer model ID and filament ID are blank, which may matter for
  AMS matching when sending is added.

One filament per print. For a 3MF with several plates, only the first is sliced, and the
settings chosen in Katana replace those saved in the file.

## Run

Linux x86-64 only. The first command downloads OrcaSlicer (about 190 MB).

    ./scripts/get-engine.sh
    cargo run --release

Open http://127.0.0.1:8088. It only accepts connections from this computer.

| Variable | Default |
|---|---|
| `PORT` | `8088` |
| `ENGINE_DIR` | `engine` |
| `DATA_DIR` | `data` (uploads and results; not cleaned up automatically) |

## Test

The smoke test slices real models, so it needs the engine installed.

    cargo build && cargo test && ./tests/smoke.sh
