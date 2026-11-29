# SPDX-License-Identifier: GPL-3.0-or-later
"""Sharing the workstation's GPU with the desktop (games).

A CUDA process that holds its context keeps a game from starting on the
same GPU (the driver logs NV_ERR_STATE_IN_USE allocating its channels),
whatever memory is free. So the long GPU jobs here give the GPU back
completely: they check yield_wanted() between steps, save where they are
and exit with YIELD_EXIT; gpujob.sh waits and starts them again, and
they carry on from the saved state.

The GPU is wanted elsewhere while the file GPU_YIELD_FILE
(/tmp/gpu-yield) exists, a Steam game runs (Steam's `reaper SteamLaunch
AppId=...` process lives as long as the game) or GameMode is active
(`gamemoded -s`, for games started with `gamemoderun`). A game that
starts while a job holds the GPU may fail its first launch (the job
needs a few seconds to let go): start it again, or touch the file
first.

GPU_YIELD=0 turns this off (to test whether a game starts beside a job).

setup() before CUDA starts: one hardware connection (fewer channels) and
at most GPU_MEM_FRACTION (0.4) of the memory.
"""
import os
import shutil
import subprocess
import time

YIELD_EXIT = 75
FLAG = os.environ.get("GPU_YIELD_FILE", "/tmp/gpu-yield")
_last = [0.0, False]


def _gamemode() -> bool:
    if not shutil.which("gamemoded"):
        return False
    try:
        r = subprocess.run(["gamemoded", "-s"], capture_output=True, text=True, timeout=5)
        return "is active" in r.stdout
    except (OSError, subprocess.TimeoutExpired):
        return False


def _steam_game() -> bool:
    try:
        return subprocess.run(["pgrep", "-f", "^[^ ]*reaper SteamLaunch AppId="], capture_output=True, timeout=5).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def yield_wanted(every: float = 10.0) -> bool:
    """True if something else wants the GPU (checked at most every `every` s)."""
    if os.environ.get("GPU_YIELD") == "0":
        return False
    now = time.monotonic()
    if now - _last[0] >= every:
        _last[0], _last[1] = now, os.path.exists(FLAG) or _steam_game() or _gamemode()
    return _last[1]


def setup():
    os.environ.setdefault("CUDA_DEVICE_MAX_CONNECTIONS", "1")
    import torch
    if torch.cuda.is_available():
        torch.cuda.set_per_process_memory_fraction(float(os.environ.get("GPU_MEM_FRACTION", "0.4")))
