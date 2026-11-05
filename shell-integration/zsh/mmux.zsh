# mmux zsh hooks (OSC 7 / OSC 133 / title / command line)
autoload -Uz add-zsh-hook 2>/dev/null
_mmux_osc() { printf '\e]%s\e\\' "$1"; }
_mmux_b64() { printf '%s' "$1" | base64 | tr -d '\n'; }
_mmux_urlpath() {
  local LC_ALL=C s="$1" out="" c i
  for (( i = 1; i <= ${#s}; i++ )); do
    c="${s[i]}"
    case "$c" in [a-zA-Z0-9/._~-]) out+="$c" ;; *) out+=$(printf '%%%02X' "'$c") ;; esac
  done
  printf '%s' "$out"
}
_mmux_precmd() {
  local ret=$?
  if [[ -n "$_mmux_ran" ]]; then _mmux_osc "133;D;$ret"; fi
  _mmux_ran=
  _mmux_osc "7;file://${HOST:-$(hostname)}$(_mmux_urlpath "$PWD")"
  _mmux_osc "2;${PWD/#$HOME/~}"
}
_mmux_preexec() {
  _mmux_ran=1
  _mmux_osc "2;$1"
  _mmux_osc "1337;MmuxCmd=$(_mmux_b64 "$1")"
  _mmux_osc "133;C"
}
add-zsh-hook precmd _mmux_precmd
add-zsh-hook preexec _mmux_preexec
# Prompt marks: wrap PS1 once per prompt so user themes that rebuild PS1 still get marks.
_mmux_mark_prompt() {
  [[ "$PS1" == *$'\e]133;A'* ]] || PS1=$'%{\e]133;A\e\\%}'"$PS1"$'%{\e]133;B\e\\%}'
}
add-zsh-hook precmd _mmux_mark_prompt
# Clipboard shim (xclip / wl-paste, Linux): first on PATH again once every rc file
# (.zprofile, .zshrc, .zlogin) has run, i.e. at the first prompt.
_mmux_shim_path() {
  add-zsh-hook -d precmd _mmux_shim_path
  [[ -n "${MMUX_SHIM_DIR:-}" ]] && path=("$MMUX_SHIM_DIR" ${path:#$MMUX_SHIM_DIR})
  return 0
}
add-zsh-hook precmd _mmux_shim_path
