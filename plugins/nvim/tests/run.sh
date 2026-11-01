#!/bin/sh
# mmux.nvim tests: headless nvim + a fake mmux broker (python3 stdlib). Safe on the host (no mux).
set -eu
cd "$(dirname "$0")"
nvim --version | head -1
exec python3 -I test_mmux_nvim.py
