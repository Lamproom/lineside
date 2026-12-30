# bash completion for lineside
_lineside_apps() {
    lineside ls --json --limit 300 2>/dev/null | grep -o '"app": *"[^"]*"' | sed 's/.*"\([^"]*\)"$/\1/' | sort -u
}

_lineside() {
    local cur=${COMP_WORDS[COMP_CWORD]}
    local prev=${COMP_WORDS[COMP_CWORD-1]}
    local commands="region retake window monitor colour ruler measure text pin keep tidy add last ls request pick share-pick portal toggle show hide status doctor bar daemon restart help --version"
    if [[ $COMP_CWORD -eq 1 ]]; then
        COMPREPLY=($(compgen -W "$commands" -- "$cur"))
        return
    fi
    case $prev in
        --app) COMPREPLY=($(compgen -W "$(_lineside_apps)" -- "$cur")); return ;;
        --since | --timeout) COMPREPLY=($(compgen -W "30m 2h 1d 1w" -- "$cur")); return ;;
        --mode) COMPREPLY=($(compgen -W "region window monitor" -- "$cur")); return ;;
        --delay | --limit | --prompt | --what | --from) return ;;
    esac
    case ${COMP_WORDS[1]} in
        region) COMPREPLY=($(compgen -W "--delay --json" -- "$cur")) ;;
        retake) COMPREPLY=($(compgen -W "--json" -- "$cur")) ;;
        window) COMPREPLY=($(compgen -W "--active --delay --json" -- "$cur")) ;;
        monitor) COMPREPLY=($(compgen -W "--focused --delay --json" -- "$cur")) ;;
        colour | color | ruler | measure) COMPREPLY=($(compgen -W "--notify" -- "$cur")) ;;
        text) COMPREPLY=($(compgen -W "--active --focused --notify" -- "$cur")) ;;
        add) COMPREPLY=($(compgen -W "--app --what --from --json" -- "$cur")) ;;
        last) COMPREPLY=($(compgen -W "--path --json --original" -- "$cur")) ;;
        keep) COMPREPLY=($(compgen -W "--off" -- "$cur")) ;;
        tidy) COMPREPLY=($(compgen -W "--dry-run --json" -- "$cur")) ;;
        ls | list) COMPREPLY=($(compgen -W "--since --app --text --limit --json" -- "$cur")) ;;
        request) COMPREPLY=($(compgen -W "--timeout --json" -- "$cur")) ;;
        pick) COMPREPLY=($(compgen -W "--mode --prompt --json" -- "$cur")) ;;
        share-pick) COMPREPLY=($(compgen -W "--allow-token --wlr" -- "$cur")) ;;
        toggle | show) COMPREPLY=($(compgen -W "--center" -- "$cur")) ;;
        status|doctor) COMPREPLY=($(compgen -W "--json" -- "$cur")) ;;
    esac
}

complete -F _lineside lineside
