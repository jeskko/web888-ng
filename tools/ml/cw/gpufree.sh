#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Start a program (a game) with the GPU free of the GPU jobs here
# (gpujob.sh / gpuyield.py): sets the yield flag, waits until no job
# holds the GPU, runs the program and clears the flag when it ends.
#
#   gpufree.sh PROGRAM [ARGS]
#   Steam, the game's launch options:  /path/to/gpufree.sh %command%
#
# Games and the jobs can share the GPU; this is for when the GPU should be
# the program's alone.
flag=${GPU_YIELD_FILE:-/tmp/gpu-yield}
touch "$flag"
i=0
while pgrep -f "^python3 (train|reallabel|teacher)\.py" >/dev/null 2>&1 && [ $i -lt 60 ]; do
	sleep 1
	i=$((i + 1))
done
"$@"
rc=$?
rm -f "$flag"
exit $rc
