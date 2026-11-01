# mmux fish integration (loaded via XDG_DATA_DIRS or `fish --init-command 'source …'`)
if status is-interactive; and test "$MMUX_SHELL_INTEGRATION" != 0; and not set -q _mmux_fish_loaded
    set -g _mmux_fish_loaded 1
    function _mmux_osc
        printf '\e]%s\e\\' $argv[1]
    end
    function _mmux_prompt --on-event fish_prompt
        set -l ret $status
        if set -q _mmux_ran
            _mmux_osc "133;D;$ret"
            set -e _mmux_ran
        end
        _mmux_osc "7;file://"(hostname)(string escape --style=url -- $PWD | string replace -a '%2F' '/')
        _mmux_osc "2;"(prompt_pwd)
        _mmux_osc "133;A"
    end
    function _mmux_preexec --on-event fish_preexec
        set -g _mmux_ran 1
        _mmux_osc "2;$argv[1]"
        _mmux_osc "1337;MmuxCmd="(printf '%s' $argv[1] | base64 | tr -d '\n')
        _mmux_osc "133;C"
    end
end
