#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# The decoder of DRM's sound (AAC and xHE-AAC) for the web UI, to
# ui/wasm/xaac.wasm: Ittiam's libxaac (Apache-2.0) with a small face
# (crates/drm-wasm/xaac/xaac.c). Apart from build-wasm.sh and optional:
# without it DRM shows the station and its texts, but is silent. AAC and
# xHE-AAC are covered by patents in some countries: NOTICE-libxaac.md.
#
#   scripts/build-xaac.sh [LIBXAAC]    (a checkout; default: fetched)
#
# In a Debian container (podman or docker) with clang and wasi-libc, or on
# this machine if NATIVE=1.
set -eu
repo=https://github.com/ittiam-systems/libxaac.git
commit=2fbadd57bca46693b7a077bcf1513131106d960c
src=$(cd "$(dirname "$0")/.." && pwd)
work=$src/target/xaac
mkdir -p "$work/o" "$src/ui/wasm"
xaac=${1:-}
if [ -z "$xaac" ]; then
	xaac=$work/libxaac
	[ -d "$xaac/.git" ] || git clone --quiet "$repo" "$xaac"
	git -C "$xaac" checkout --quiet "$commit"
fi
xaac=$(cd "$xaac" && pwd)
cat > "$work/build.sh" <<'B'
set -eu
xaac=$1 face=$2 work=$3
cd "$work"
rm -f o/*.o
{
	# shellcheck disable=SC2016
	for f in common/common.cmake decoder/libxaacdec.cmake decoder/drc_src/libxaacdec_drc.cmake decoder/x86/libxaacdec_x86.cmake; do
		grep -oE '/[^" ]*\.c"' "$xaac/$f" | tr -d '"' | sed "s#^#$xaac#"
	done
	echo "$face/xaac.c"
} | sort -u > sources
# X86: the plain C versions of what other processors have in assembler
flags="--target=wasm32-wasi -Os -w -DNDEBUG -fwrapv -fvisibility=hidden -ffunction-sections -fdata-sections -DLOUDNESS_LEVELING_SUPPORT -DX86 -D_X86_ -I$face -I$xaac/common -I$xaac/decoder -I$xaac/decoder/drc_src"
xargs -P "$(nproc)" -I{} sh -c "clang $flags -c {} -o o/\$(basename {}).o" < sources
clang --target=wasm32-wasi -Os -nostartfiles o/*.o -Wl,--no-entry -Wl,--export-dynamic \
	-Wl,--gc-sections -Wl,-z,stack-size=1048576 -Wl,--strip-all -lm -o xaac.wasm
B
if [ "${NATIVE:-}" = 1 ]; then
	sh "$work/build.sh" "$xaac" "$src/crates/drm-wasm/xaac" "$work"
else
	engine=$(command -v podman || command -v docker)
	"$engine" run --rm -v "$xaac:/xaac:ro" -v "$src/crates/drm-wasm/xaac:/face:ro" -v "$work:/work" \
		docker.io/library/debian:13-slim sh -c "
			apt-get -qq update >/dev/null
			apt-get -qq install -y --no-install-recommends clang lld wasi-libc libclang-rt-dev-wasm32 >/dev/null 2>&1
			sh /work/build.sh /xaac /face /work"
fi
cp "$work/xaac.wasm" "$src/ui/wasm/xaac.wasm"
ls -l "$src/ui/wasm/xaac.wasm"
