# Third-Party Notices

This distribution packages the Retrom WebAssembly build of `cmvs-rs` (MIT OR Apache-2.0) together with its runtime dependencies and bundled OFL CJK font.

## Bundled Runtime Font

- **Noto Sans SC** (Google Fonts commit `a85815a42757630ce188fdad368c2dfc444d4773`)
  - License: SIL Open Font License 1.1 (included in `FONT-OFL.txt`)
  - SHA-256: `a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da`

## Retrom Browser Integration Dependencies

- `glow` 0.17.0 — MIT OR Apache-2.0 OR Zlib (WebGL2 backend enabled via `wgpu/webgl`)
- `wgpu-core-deps-wasm` 30.0.2 — MIT OR Apache-2.0
- `slotmap` 1.1.1 — Zlib
- `esbuild` 0.27.0 — MIT (build-time bundler for `cmvs.mjs` / `cmvs-worker.mjs`)

## Upstream `cmvs-rs` Third-Party Notices

See `LICENSE-MIT`, `LICENSE-APACHE`, and the upstream `THIRD_PARTY_NOTICES.txt` included in `cmvs-source.tar.gz`, summarized below:

- `CMVS-Engine` format reference (MIT, Copyright (c) 2017 X'moe)
- `oxideav-theora` 0.0.12 reference for `cmvs-video` (MIT, Copyright (c) 2026 Karpelès Lab Inc.)
- `lewton` 0.10.2 (MIT OR Apache-2.0), `ogg` 0.8.0 / 0.9.2 (MIT OR Apache-2.0), `rodio` 0.23.0 (MIT OR Apache-2.0)
- `ab_glyph` 0.2.32 (Apache-2.0), `owned_ttf_parser` 0.25.1 (Apache-2.0), `ttf-parser` 0.25.1 (MIT OR Apache-2.0)
- `encoding_rs` 0.8.44 ((Apache-2.0 OR MIT) AND BSD-3-Clause)
- `wgpu` 30.0.2, `wgpu-core`, `wgpu-hal`, `wgpu-types`, `naga` (MIT OR Apache-2.0)
- `wasm-bindgen` 0.2.130, `web-sys` 0.3.107, `wasm-bindgen-futures` 0.4.80 (MIT OR Apache-2.0)
