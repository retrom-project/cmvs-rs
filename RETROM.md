# Retrom browser integration

`main` mirrors upstream `Shizuku-in/cmvs-rs`. Retrom maintains `retrom/gdae2df5a4538`,
based on upstream commit `dae2df5a453807eb7127d5af149ab5ede7190159`.
Use `feat/*`, `fix/*`, `build/*`, or `sync/upstream-*` branches for changes.
The authoritative baseline, ABI, and immutable release names are in `retrom-fork.json`.

## Architecture

- `crates/cmvs-retrom` compiles `cmvs-core`, `cmvs-host`, `cmvs-audio` (`mixer` feature for full
  CMVS + CVNS software mixing), `cmvs-video` (`TheoraFactory` pure-Rust MGV decoding), `cmvs-font`,
  and `cmvs-wgpu` (WebGPU + WebGL2 via `wgpu/webgl`) to `wasm32-unknown-unknown` with
  `wasm-bindgen 0.2.130`.
- Game files arrive on demand over Retrom Public Content I/O via a dedicated Web Worker
  using `SharedArrayBuffer` + `Atomics.wait` with a bounded 16 MiB 64 KiB block LRU cache.
  Multi-GB `.cpz` archives are never materialized wholesale in `ON_DEMAND` mode.
- Native `/user/` saves (`system.dat`, `cmvs.cfg`/`cvns.cfg`, CMVS `CSV2` `saveNNN.dat`, CVNS
  `CSS0` `save000.dat` and `CSP1` `saveNNN.dat`, including standard and quick save slots) run
  through `SaveStore` and synchronize via Retrom `GAME_SAVE` checkpoints.
- Audio streams interleaved stereo f32 PCM from the Worker directly to `audio-worklet.mjs`.
- Rendering automatically selects WebGPU -> WebGL2 (`wgpu/webgl`) -> Worker-side CPU
  `OffscreenCanvas` 2D fallback, coalescing VM slices per tick to keep frame pacing smooth under
  rapid-click/skip load.
- Any in-game text/comment input dialog uses a custom self-drawn DOM overlay (`dialogs.mjs`) and
  never calls browser native `alert`, `confirm`, or `prompt`.
- Text rendering uses a pinned OFL CJK font (`font.ttf`); no OS font picker is ever triggered.

## Build candidate

```sh
.github/rpg-runtime/build-candidate.sh /absolute/empty/output
```
