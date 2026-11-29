#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Run a GPU job (train.py, reallabel.py) so that it gives the GPU back
# when the desktop wants it (gpuyield.py):
#
#   ./gpujob.sh python3 train.py ...
#
# At idle CPU and I/O priority. While /tmp/gpu-yield (GPU_YIELD_FILE)
# exists it waits (with GPU_YIELD_GAMES=1 also while a Steam game runs or
# GameMode is active); the job exits with 75 when it
# yields mid-way, and starts again here, carrying on from its saved state.
# GPU_YIELD=0: never yield (to test a game beside the job).
flag=${GPU_YIELD_FILE:-/tmp/gpu-yield}
busy() {
	[ "${GPU_YIELD:-1}" = 0 ] && return 1
	[ -e "$flag" ] && return 0
	[ "${GPU_YIELD_GAMES:-0}" = 1 ] || return 1
	pgrep -f "^[^ ]*reaper SteamLaunch AppId=" >/dev/null 2>&1 && return 0
	command -v gamemoded >/dev/null 2>&1 && gamemoded -s 2>/dev/null | grep -q "is active"
}
while :; do
	if busy; then
		echo "gpujob: GPU wanted elsewhere, waiting" >&2
		while busy; do sleep 30; done
	fi
	chrt --idle 0 ionice -c 3 "$@"
	rc=$?
	[ "$rc" -eq 75 ] || exit "$rc"
	echo "gpujob: yielded the GPU" >&2
	sleep 5
done
