# libxaac in the web UI (`xaac.wasm`)

The sound of DRM broadcasts is decoded in the browser by **libxaac**
(<https://github.com/ittiam-systems/libxaac>, commit 2fbadd5), Copyright (C)
2018 The Android Open Source Project, originally developed and contributed by
Ittiam Systems Pvt. Ltd, Bangalore. Licensed under the Apache License,
Version 2.0 (<https://www.apache.org/licenses/LICENSE-2.0>). It is
unmodified; `scripts/build-xaac.sh` compiles its decoder to WebAssembly with a
small interface of ours (`crates/drm-wasm/xaac/`). The rest of the DRM
receiver (`crates/drm`) is our own, from the standard.

## Patents

libxaac decodes AAC and xHE-AAC, which are covered by patents in some
countries. Its licence grants its contributors' patents, not others'; we have
no patent licence and can't give one. If you sell receivers with this
software, or otherwise use it in business, check whether you need one.

## Leaving it out

It is one file, and everything else works without it (DRM then shows the
station and its texts, and is silent):

* on a receiver: delete `xaac.wasm` from the UI's directory;
* in a build of the UI: don't run `scripts/build-xaac.sh`; in CI: set the
  repository's Actions variable `DRM_SOUND` to `off`;
* in the OS image: `PACKAGECONFIG:remove:pn-web888d-ui = "drm-sound"`.
