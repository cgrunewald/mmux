# mmux bash integration. Used as: bash --rcfile <dir>/bash/mmux.bash
if [[ -f ~/.bashrc ]]; then source ~/.bashrc; fi
# Clipboard shim (xclip / wl-paste, Linux): first on PATH again, even if ~/.bashrc reset PATH.
if [[ "${MMUX_SHELL_INTEGRATION:-1}" != 0 && -n "${MMUX_SHIM_DIR:-}" ]]; then
  _mmux_p=":$PATH:"
  while [[ "$_mmux_p" == *":$MMUX_SHIM_DIR:"* ]]; do _mmux_p="${_mmux_p/":$MMUX_SHIM_DIR:"/:}"; done
  _mmux_p="${_mmux_p#:}"; _mmux_p="${_mmux_p%:}"
  PATH="$MMUX_SHIM_DIR${_mmux_p:+:$_mmux_p}"; unset _mmux_p
fi
if [[ "${MMUX_SHELL_INTEGRATION:-1}" != 0 && -z "${_MMUX_BASH_LOADED:-}" ]]; then
  _MMUX_BASH_LOADED=1
  _mmux_osc() { printf '\e]%s\e\\' "$1"; }
  _mmux_urlpath() {
    local LC_ALL=C s="$1" out="" c i
    for (( i = 0; i < ${#s}; i++ )); do
      c="${s:i:1}"
      case "$c" in [a-zA-Z0-9/._~-]) out+="$c" ;; *) out+=$(printf '%%%02X' "'$c") ;; esac
    done
    printf '%s' "$out"
  }
  _mmux_ran=
  _mmux_in_prompt=
  _mmux_preexec() {
    # DEBUG trap fires for every simple command; only act once per interactive command line.
    [[ -n "$_mmux_in_prompt" ]] && return
    [[ -n "$COMP_LINE" ]] && return
    [[ "$BASH_COMMAND" == _mmux_* ]] && return
    _mmux_in_prompt=1
    _mmux_ran=1
    local cmd; cmd=$(HISTTIMEFORMAT= history 1 | sed -E 's/^ *[0-9]+ *//')
    _mmux_osc "2;$cmd"
    _mmux_osc "1337;MmuxCmd=$(printf '%s' "$cmd" | base64 | tr -d '\n')"
    _mmux_osc "133;C"
  }
  _mmux_precmd() {
    local ret=$?
    if [[ -n "$_mmux_ran" ]]; then _mmux_osc "133;D;$ret"; fi
    _mmux_ran=
    _mmux_osc "7;file://${HOSTNAME}$(_mmux_urlpath "$PWD")"
    _mmux_osc "2;${PWD/#$HOME/\~}"
    _mmux_in_prompt=
  }
  PROMPT_COMMAND="_mmux_precmd${PROMPT_COMMAND:+; $PROMPT_COMMAND}"
  [[ "$PS1" == *'133;A'* ]] || PS1='\[\e]133;A\e\\\]'"$PS1"'\[\e]133;B\e\\\]'
  trap '_mmux_preexec' DEBUG
  _mmux_in_prompt=1
fi
