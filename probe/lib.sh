# Helpers of the probes. Nothing in here stops at the first problem.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
server=$root/dist/lagune-server
dmg=$root/dist/Lagune.dmg
out=$root/out/${PROBE:-x}
mkdir -p "$out"
work=$(mktemp -d)
app=/Applications/Lagune.app
lagune=$app/Contents/Helpers/lagune
state=$HOME/.local/state/lagune
password="correct horse battery"
port=4850
say() { echo; echo "== $(date +%T) $*"; }
result() { echo "RESULT $*"; echo "$*" >> "$out/results.txt"; }
events() { osascript -e "tell application \"System Events\" to $*"; }
ui() { events "tell process \"Lagune\" to $*"; }
key() { events "key code $1"; }
type() { events "keystroke \"$1\""; }
syncs() { pgrep -f "Helpers/lagune sync $HOME"; }
count() { syncs | wc -l | tr -d ' '; }
json() { "$lagune" status --json; }
state_is() { [ "$(json | plutil -extract state raw -)" = "$1" ]; }
try_for() { # seconds, command
  local end=$((SECONDS + $1)); shift
  until "$@" > /dev/null 2>&1; do [ $SECONDS -lt $end ] || return 1; sleep 0.3; done
}
has_window() { ui 'get name of window "Lagune"'; }
texts() {
  osascript -e 'tell application "System Events" to tell process "Lagune"
    set texts to ""
    repeat with part in (get entire contents of window "Lagune")
      try
        set texts to texts & (value of part as text) & linefeed
      end try
    end repeat
    return texts
  end tell'
}
shows() { texts | grep -qF "$1"; }
item="menu bar item 1 of menu bar 2"
label() { ui "get description of $item"; }
says() { label | grep -qF "$1"; }
menu() {
  ui "click $item" > /dev/null 2>&1 &
  click=$!
  try_for 20 ui "get menu 1 of $item"
}
closed() { wait "$click" || true; }
choose() { menu; ui "click menu item \"$1\" of menu 1 of $item"; closed; }
shot() { screencapture -x "$out/$1.png"; }
start() { open "$app" --args -AppleLanguages "(${1:-en})"; }
begin_server() { "$server" serve "$work/server" 127.0.0.1:$port >> "$work/server.log" 2>&1 & server_pid=$!; try_for 20 "$server" health 127.0.0.1:$port; }
other() { XDG_STATE_HOME=$work/other "$lagune" "$@"; }
install() {
  local volume=$work/volume
  hdiutil attach -nobrowse -readonly -mountpoint "$volume" "$dmg" > /dev/null
  rm -rf "$app"; cp -R "$volume/Lagune.app" /Applications
  hdiutil detach "$volume" > /dev/null
}
# Everything is synced after this, without a second factor.
ready() {
  install
  mkdir -p "$work/server" "$work/there" ~/Lagune
  echo "$password" | "$server" create "$work/server" ada
  begin_server
  [ -z "${line:-}" ] || { mode pass; python3 "$root/probe/proxy.py" $line $port "$work/mode" & sleep 1; }
  echo "$password" | other login http://127.0.0.1:$port ada other
  other sync "$work/there" 2> /dev/null &
  echo hello > ~/Lagune/hello.txt
  echo "$password" | "$lagune" login http://127.0.0.1:${line:-$port} ada mac
  defaults write de.lucakammerer.lagune folder "$HOME/Lagune"
  start en
  try_for 60 says "Up to date" || result "SETUP the app does not sync: $(label) $(json)"
}
finish() {
  pkill -9 -x Lagune; kill -CONT $(syncs) 2> /dev/null; pkill -9 -f Helpers/lagune; pkill -9 -f lagune-server
  tail -50 "$work/server.log" 2> /dev/null > "$out/server.log"
  echo; echo "=== RESULTS ${PROBE:-}"; cat "$out/results.txt" 2> /dev/null
  exit 0
}
mode() { echo "$*" > "$work/mode.new"; mv "$work/mode.new" "$work/mode"; }
press() { ui "click button 1 of group 1 of window \"Lagune\""; }
apps() { pgrep -x Lagune | wc -l | tr -d ' '; }
devices() { other devices | sed 's/^[^"]*"\([^"]*\)".*/\1/' | tr '\n' ','; }
# Every new label for so many seconds, and every other process.
follow() {
  local name=$1 end=$((SECONDS + $2)) from=$SECONDS last="" now pids=""
  while [ $SECONDS -lt $end ]; do
    now="$(label 2>&1 | cut -c1-80)"; pids="$pids $(syncs | tr '\n' '+')"
    [ "$now" = "$last" ] || { result "$name after $((SECONDS - from)) s: $now | $(json | plutil -extract silent raw - 2>&1 | cut -c1-20)"; last=$now; }
    sleep 1
  done
  result "$name: processes of sync in that time: $(tr ' ' '\n' <<< "$pids" | sort -u | grep -c .)"
}
sign_in_as() { sleep 1; ui "set frontmost to true"; type "$1"; key 48; type ada; key 48; type "$password"; press; }
ask_sign_out() { menu; type Sign; key 36; try_for 20 ui 'get button "Sign out" of sheet 1 of window "Lagune"'; key 36; }
sheet() { ui 'get value of every static text of sheet 1 of window "Lagune"' 2>&1 | cut -c1-260; }
