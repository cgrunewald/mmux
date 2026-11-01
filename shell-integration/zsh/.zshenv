# mmux: restore the user's ZDOTDIR and load their .zshenv, then hook in from .zshrc.
if [[ -n "${MMUX_ORIG_ZDOTDIR+x}" ]]; then
  ZDOTDIR="$MMUX_ORIG_ZDOTDIR"; unset MMUX_ORIG_ZDOTDIR
  [[ -z "$ZDOTDIR" ]] && unset ZDOTDIR
else
  unset ZDOTDIR
fi
_mmux_dir="${MMUX_SHELL_INTEGRATION_DIR:-}"
[[ -f "${ZDOTDIR:-$HOME}/.zshenv" ]] && source "${ZDOTDIR:-$HOME}/.zshenv"
if [[ -o interactive && "${MMUX_SHELL_INTEGRATION:-1}" != 0 && -n "$_mmux_dir" ]]; then
  # .zshrc runs after .zshenv; defer our hooks with precmd registration (works even if .zshrc resets them).
  source "$_mmux_dir/zsh/mmux.zsh"
fi
unset _mmux_dir
