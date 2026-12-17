# fish completion for lineside
function __lineside_apps
    lineside ls --json --limit 300 2>/dev/null | string match -r -g '"app": *"([^"]*)"' | sort -u
end

set -l commands region window monitor colour color last ls list request pick share-pick toggle show hide status bar daemon restart help
complete -c lineside -f
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -l version -d 'print the version'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a region -d 'pick a region with two clicks and keep it'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a window -d 'one click on a window'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a monitor -d 'one click on a monitor'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a colour -d 'pick a pixel and copy its hex'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a last -d 'the newest shot (or the Nth newest)'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a ls -d 'the shelf, newest first'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a request -d 'ask for a shot and wait for it'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a pick -d 'a selection on the live screen, no shot'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a share-pick -d 'the screen-share picker for the portal'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a toggle -d 'open or close the drawer from the clicked lamp'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a show -d 'open the drawer'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a hide -d 'close the drawer'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a status -d 'the count, the shelf and waiting asks'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a bar -d 'the waybar module (JSON lines)'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a daemon -d 'run the daemon in the foreground'
complete -c lineside -n "not __fish_seen_subcommand_from $commands" -a restart -d 'restart the daemon and the board'
complete -c lineside -n "__fish_seen_subcommand_from region window monitor" -l delay -x -d 'wait before freezing the screen'
complete -c lineside -n "__fish_seen_subcommand_from window" -l active -d 'the window with focus, no asking'
complete -c lineside -n "__fish_seen_subcommand_from monitor" -l focused -d 'the monitor with focus, no asking'
complete -c lineside -n "__fish_seen_subcommand_from colour color" -l notify -d 'also send it as a notification'
complete -c lineside -n "__fish_seen_subcommand_from last" -l path -d 'print only the path'
complete -c lineside -n "__fish_seen_subcommand_from ls list" -l since -x -a "30m 2h 1d 1w" -d 'only this recent'
complete -c lineside -n "__fish_seen_subcommand_from ls list" -l app -x -a "(__lineside_apps)" -d 'only this app'
complete -c lineside -n "__fish_seen_subcommand_from ls list" -l limit -x -d 'at most this many'
complete -c lineside -n "__fish_seen_subcommand_from request" -l timeout -x -a "30m 2h 1d" -d 'give up after this long'
complete -c lineside -n "__fish_seen_subcommand_from pick" -l mode -x -a "region window monitor" -d 'what to pick'
complete -c lineside -n "__fish_seen_subcommand_from pick" -l prompt -x -d 'what the selection is for'
complete -c lineside -n "__fish_seen_subcommand_from share-pick" -l allow-token -d 'the portal allows a restore token (ignored)'
complete -c lineside -n "__fish_seen_subcommand_from toggle show" -l center -d 'open centered on the screen'
complete -c lineside -n "__fish_seen_subcommand_from region window monitor last ls list request pick status" -l json -d 'print JSON'
