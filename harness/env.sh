# Sourced first in every shell. Put toolchains first on PATH and turn off
# interactive prompts so agent shells never hang.
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
# cargo-nextest (mise has it installed but no project pins it): put the binary itself on PATH, read-only.
for d in "$HOME"/.local/share/mise/installs/aqua-nextest-rs-nextest-cargo-nextest/*/; do [ -x "$d/cargo-nextest" ] && export PATH="${d%/}:$PATH"; done
export GIT_TERMINAL_PROMPT=0
export CARGO_TERM_COLOR=never
cd "$(git -C "$(dirname "${BASH_SOURCE[0]:-$0}")" rev-parse --show-toplevel)" 2>/dev/null || true
