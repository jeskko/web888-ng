# SPDX-License-Identifier: GPL-3.0-or-later
"""Sharing the workstation's GPU with the desktop (games).

A game and a CUDA job share the GPU (time-sliced; checked 2026-11-29
with WoW under Lutris and a train.py run side by side). When the GPU
should be free anyway (a heavy game, or to rule the job out), the long
GPU jobs here give it back completely: they check yield_wanted()
between steps, save where they are and exit with YIELD_EXIT; gpujob.sh
waits and starts them again, and they carry on from the saved state.

The GPU is wanted elsewhere while the file GPU_YIELD_FILE
(/tmp/gpu-yield) exists (gpufree.sh sets it around a program). With
GPU_YIELD_GAMES=1 also while a Steam game runs (Steam's `reaper
SteamLaunch AppId=...` process) or GameMode is active (`gamemoded -s`).
GPU_YIELD=0 turns yielding off.

setup() before CUDA starts: one hardware connection and at most
GPU_MEM_FRACTION (0.4) of the memory.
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
        games = os.environ.get("GPU_YIELD_GAMES") == "1"
        _last[0], _last[1] = now, os.path.exists(FLAG) or (games and (_steam_game() or _gamemode()))
    return _last[1]


def setup():
    os.environ.setdefault("CUDA_DEVICE_MAX_CONNECTIONS", "1")
    import torch
    if torch.cuda.is_available():
        torch.cuda.set_per_process_memory_fraction(float(os.environ.get("GPU_MEM_FRACTION", "0.4")))
