# Katana

A small local web app, written in Rust, for slicing models for a Bambu Lab X1 Carbon.
It provides the interface and G-code preview; slicing is done by
[OrcaSlicer](https://github.com/OrcaSlicer/OrcaSlicer), run as a separate program.

## Status

- Working: upload, settings, job handling, layer preview, download. Tested with a **fake** engine.
- Not yet verified: slicing with a real OrcaSlicer. The command-line arguments in
  `src/engine.rs` still need checking against it.
- Not built: sending prints to the printer.

Don't print its output until real slicing has been verified.

## Run

Extract an OrcaSlicer AppImage into `engine/` (giving `engine/squashfs-root/AppRun`), then:

    cargo run --release

Open http://127.0.0.1:8088. It only accepts connections from this computer.

| Variable | Default |
|---|---|
| `PORT` | `8088` |
| `ENGINE_DIR` | `engine/squashfs-root` |
| `DATA_DIR` | `data` (uploads and results; not cleaned up automatically) |

## Test

    cargo build && cargo test && ./tests/smoke.sh
