#!/bin/bash
# Uses target/mac/Lagune.dmg like somebody who has just downloaded it: with the keyboard and the menu, a
# server on this computer, and the real keychain and home folder. Only for a runner, because it replaces
# ~/Lagune and the login of whoever runs it. The pictures are in target/mac/shots.
# usage: mac/test.sh <lagune-server>
set -Eeuo pipefail
[ -n "${CI:-}" ] || { echo "only for a runner" >&2; exit 1; }
server=$(realpath "$1")
cd "$(dirname "$0")/../target/mac"
shots=$PWD/shots
work=$(mktemp -d)
mkdir -p shots
app=/Applications/Lagune.app
lagune=$app/Contents/Helpers/lagune
password="correct horse battery"

say() { echo "== $*"; }
fail() {
  echo "::error::$*"
  screencapture -x "$shots/failed.png" || true
  "$lagune" status --json || true
  ps -axo pid,ppid,etime,command | grep -i lagune || true
  ui "get entire contents of every window" || true
  head -c 6000 ~/Library/Logs/DiagnosticReports/*agune* || true
  exit 1
}
trap 'fail "line $LINENO"' ERR
# Until a command succeeds. `limit` is for what takes longer than a minute.
wait_for() {
  local problem=$1 end=$((SECONDS + ${limit:-60}))
  shift
  until "$@" > /dev/null 2>&1; do
    [ $SECONDS -lt $end ] || fail "$problem"
    sleep 0.3
  done
}
events() { osascript -e "tell application \"System Events\" to $*"; }
ui() { events "tell process \"Lagune\" to $*"; }
key() { events "key code $1"; }
type() { events "keystroke \"$1\""; }
# The only button there, or the first one.
press() { ui "click button 1 of group 1 of window \"Lagune\""; }
# Those of the app, and not of the other computer below.
syncs() { pgrep -f "Helpers/lagune sync $HOME"; }
no_syncs() { ! syncs; }
is_one() { [ "$(pgrep -x Lagune | wc -l)" -eq 1 ]; }
is_state() { [ "$("$lagune" status --json | plutil -extract state raw - || true)" = "$1" ]; }
# By its name, because what macOS suggests for a password is a window too.
has_window() { ui "get name of window \"Lagune\""; }
no_window() { ! has_window; }
is_window_count() { [ "$(ui "count windows")" -eq "$1" ]; }
# What the windows say to VoiceOver.
shows() {
  osascript -e 'tell application "System Events" to tell process "Lagune"
    set texts to ""
    repeat with area in windows
      repeat with part in (get entire contents of area)
        try
          set texts to texts & (value of part as text) & linefeed
        end try
      end repeat
    end repeat
    return texts
  end tell' | grep -qF "$1"
}
# What the status item says to VoiceOver.
item="menu bar item 1 of menu bar 2"
says() { ui "get description of $item" | grep -qF "$1"; }
menu() {
  # It only returns when the menu is closed.
  ui "click $item" > /dev/null 2>&1 &
  click=$!
  wait_for "the menu does not open" ui "get menu 1 of $item"
}
closed() { wait "$click" || true; }
choose() {
  menu
  ui "click menu item \"$1\" of menu 1 of $item"
  closed
}
picture() {
  local place
  sleep 1
  place=$(ui "get {position, size} of window \"Lagune\"" | tr -d ' ')
  screencapture -x -R "$place" "$shots/$1.png"
}
picture_of_mark() { screencapture -x -R 700,0,324,24 "$shots/$1.png"; }
picture_of_menu() {
  menu
  sleep 1
  screencapture -x "$shots/$1.png"
  key 53
  closed
}
start() { open "$app" --args -AppleLanguages "($1)"; }
quit() {
  choose "$1"
  wait_for "the app does not end" eval '! pgrep -x Lagune'
  no_syncs || fail "lagune outlives the app"
}
serve() {
  "$server" serve "$work/server" 127.0.0.1:4850 >> "$work/server.log" 2>&1 &
  server_process=$!
  wait_for "the server does not start" "$server" health 127.0.0.1:4850
}
# In the window, which has just come.
sign_in() {
  sleep 1
  ui "set frontmost to true"
  type "${2:-localhost:4850}"
  key 48
  type ada
  key 48
  type "$1"
  press
}
# Each counts once.
new_code() {
  sleep $((31 - $(date +%s) % 30))
  type "$(code)"
  press
}
# With the keys, which the question has to get too.
sign_out() {
  menu
  type Sign
  key 36
  wait_for "it does not ask" ui "get button \"Sign out\" of sheet 1 of window \"Lagune\""
}
dark() { events "tell appearance preferences to set dark mode to $1"; }

say "The image, and the app in it"
shasum -a 256 -c Lagune.dmg.sha256
volume=$work/volume
hdiutil attach -nobrowse -readonly -mountpoint "$volume" Lagune.dmg
codesign --verify --deep --strict --verbose=2 "$volume/Lagune.app"
for program in MacOS/Lagune Helpers/lagune; do
  lipo "$volume/Lagune.app/Contents/$program" -verify_arch arm64 x86_64
done
grep -q security-framework "$volume/Lagune.app/Contents/Resources/THIRD_PARTY.txt"
open "$volume/Lagune.app"
wait_for "it does not start from the image" has_window
sips -s format png "$volume/Lagune.app/Contents/Resources/Lagune.icns" --out "$shots/icon.png" > /dev/null
cp -R "$volume/Lagune.app" /Applications
open "$app"
is_installed() { is_one && ps -o command= -p "$(pgrep -x Lagune)" | grep "^$app"; }
wait_for "the one from the image does not make way" is_installed
pkill -x Lagune
wait_for "it does not end" eval '! pgrep -x Lagune'
hdiutil detach "$volume"
for _ in 1 2 3; do
  open -n "$app" &
  open -n "$app" &
  sleep 5
  is_one || fail "of two that start at once, not one stays: $(pgrep -x Lagune | wc -l)"
  pkill -x Lagune
  wait_for "it does not end" eval '! pgrep -x Lagune'
done

say "A server with an account that has a second factor"
mkdir "$work/server"
echo "$password" | "$server" create "$work/server" ada
sqlite3 "$work/server/accounts.sqlite" "INSERT INTO second_factors SELECT id, zeroblob(20), 0 FROM accounts"
trap 'kill $(jobs -p) || true' EXIT
serve
code() {
  python3 -c '
import hashlib, hmac, time
digest = hmac.digest(bytes(20), (int(time.time()) // 30).to_bytes(8, "big"), "sha1")
start = digest[-1] & 15
print(f"{(int.from_bytes(digest[start:start + 4], "big") & 0x7fffffff) % 10**6:06}")'
}
# Another computer, which sees what arrives.
other() { XDG_STATE_HOME=$work/other "$lagune" "$@"; }
printf '%s\n%s\n' "$password" "$(code)" | other login http://127.0.0.1:4850 ada other
mkdir "$work/there"
other sync "$work/there" 2> /dev/null &
wait_for "the other computer does not sync" pgrep -f "sync $work/there"

say "Sign in with the keyboard, in both languages"
rm -rf ~/Lagune
mkdir -p ~/Lagune/letters
for number in $(seq 300); do echo "letter $number" > ~/Lagune/letters/"$number.txt"; done
head -c 20000000 /dev/urandom > ~/Lagune/film.bin
ln -s letters ~/Lagune/link
for language in en de; do
  start $language
  wait_for "no window" has_window
  for is_dark in false true; do
    dark $is_dark
    picture "sign-in-$language-$is_dark"
  done
  [ $language = de ] || { pkill -x Lagune; wait_for "it does not end" eval '! pgrep -x Lagune'; }
done
dark false
# Without `https`, and with a certificate that nobody trusts.
openssl req -x509 -newkey rsa:2048 -nodes -subj /CN=localhost -days 1 -keyout "$work/key" -out "$work/certificate" 2> /dev/null
openssl s_server -accept 4851 -key "$work/key" -cert "$work/certificate" -quiet > /dev/null 2>&1 &
sign_in "a wrong one" 0.0.0.0:4851
wait_for "a wrong certificate is not named" shows "Das Zertifikat des Servers"
picture sign-in-certificate
type "localhost:4850"
press
wait_for "a wrong password is not named" shows "Passwort ist falsch"
picture sign-in-wrong-password
type "$password"
press
wait_for "nobody asks for the code" shows "auch den Code"
picture sign-in-code
new_code
wait_for "it does not sign in" is_state stopped
grep -q '^keychain ' ~/.local/state/lagune/login || fail "the token is in the file"
! grep -rq "$password" ~/.local/state/lagune || fail "the password is on the disk"

say "Choose the folder, and sync it"
sleep 2
for is_dark in false true; do
  dark $is_dark
  picture "folder-de-$is_dark"
done
# The home folder contains what Lagune keeps itself. The dialog refuses it, and stays.
{ press > /dev/null 2>&1 || true; } &
wait_for "no dialog" is_window_count 2
ui "get name of every window"
events 'keystroke "h" using {command down, shift down}'
sleep 2
key 36
wait_for "the dialog takes the home folder" shows "was sich Lagune selbst merkt"
screencapture -x "$shots/home-folder-de.png"
key 36
sleep 1
key 53
wait_for "the dialog stays" is_window_count 1
key 36
sleep 0.7
picture_of_mark mark-syncing
wait_for "it does not sync" is_state synced
is_same() { diff -r -x .cloud-unfinished -x link ~/Lagune "$work/there"; }
wait_for "the files do not arrive" is_same
wait_for "the menu bar does not say so" says "Auf dem neuesten Stand"
menu
ui "get value of attribute \"AXMenuItemMarkChar\" of menu item \"Bei der Anmeldung am Mac starten\" of menu 1 of $item" | grep -q ✓
key 53
closed

say "Pause"
choose Pause
wait_for "it does not pause" says Pause
echo paused > ~/Lagune/paused.txt
picture paused-de
picture_of_menu menu-paused-de
sleep 12
[ ! -e "$work/there/paused.txt" ] || fail "it sends something during a pause"
choose Weiter
wait_for "it does not go on" is_same

say "lagune crashes"
for _ in 1 2; do
  old=$(syncs)
  kill -9 "$old"
  wait_for "nobody sees the crash" says "startet gleich neu"
  picture crashed-de
  wait_for "it does not start again" syncs
  [ "$(syncs)" != "$old" ] || fail "it is the old one"
done
echo crashed > ~/Lagune/crashed.txt
wait_for "it does not go on after a crash" is_same
[ "$(syncs | wc -l)" -eq 1 ] || fail "two of them run"

say "The Mac sleeps, or at least both stand still"
kill -STOP "$(syncs)" "$(pgrep -x Lagune)"
echo asleep > "$work/there/asleep.txt"
sleep 35
kill -CONT "$(syncs)" "$(pgrep -x Lagune)"
wait_for "it does not wake up" is_same
[ "$(find ~/Lagune -name '*.txt' | wc -l)" -eq 303 ] || fail "something is gone"

say "lagune stands still"
kill -STOP "$(syncs)"
echo stuck > ~/Lagune/stuck.txt
limit=120 wait_for "nobody sees that nothing happens" says "braucht dich"
picture stuck-de
press
wait_for "it does not go on" is_same
[ "$(syncs | wc -l)" -eq 1 ] || fail "two of them run"

say "The folder is away for a while"
mv ~/Lagune ~/elsewhere
wait_for "nobody misses the folder" says "braucht dich"
picture away-de
picture_of_mark mark-away
sleep 12
[ "$(find "$work/there" -name '*.txt' | wc -l)" -eq 304 ] || fail "it deletes what it does not see"
mv ~/elsewhere ~/Lagune
wait_for "it does not find the folder again" says "Auf dem neuesten Stand"

say "All pictures, and no process is left"
for language in de en; do
  for is_dark in false true; do
    dark $is_dark
    picture_of_menu "menu-$language-$is_dark"
    open "$app"
    wait_for "no window" has_window
    picture "overview-$language-$is_dark"
  done
  if [ $language = de ]; then
    quit "Lagune beenden"
    start en
    wait_for "it does not sync after a start" says "Up to date"
  fi
done
echo last > ~/Lagune/last.txt
wait_for "it does not sync after a start" is_same
# As by the system, or a crash of the app.
pkill -9 -x Lagune
wait_for "lagune outlives the app" no_syncs
start en
wait_for "it does not start again" says "Up to date"
choose "Last changes"
wait_for "no window" has_window
sleep 1
events 'keystroke "w" using command down'
wait_for "the window does not get the keys" no_window

say "Quit as at the end of a session"
osascript -e 'tell application "Lagune" to quit'
wait_for "the app does not end" eval '! pgrep -x Lagune'
no_syncs || fail "lagune outlives the app"
start en
wait_for "it does not start again" says "Up to date"
# It takes a moment then, and whoever opens it again meanwhile wants it to stay.
kill -STOP "$(syncs)"
osascript -e 'tell application "Lagune" to quit' > /dev/null 2>&1 &
sleep 1
open "$app"
sleep 5
wait_for "it does not stay" says "Up to date"
echo again > ~/Lagune/again.txt
wait_for "it does not go on" is_same
kill -STOP "$(syncs)"
osascript -e 'tell application "Lagune" to quit'
wait_for "the app does not end" eval '! pgrep -x Lagune'
no_syncs || fail "lagune outlives the app"

say "The server is away for a while"
start en
wait_for "it does not start again" says "Up to date"
kill "$server_process"
wait_for "nobody misses the server" says "No connection to the server"
serve
wait_for "it does not find the server again" says "Up to date"

say "Sign out, at first without an answer"
kill -STOP "$server_process"
sign_out
key 36
wait_for "nobody says that it takes a moment" says "One moment"
picture stopping-en
wait_for "it waits for ever" shows "This Mac is still signed in"
picture still-signed-in-en
# That cancels.
key 36
kill -CONT "$server_process"
wait_for "it does not go on" says "Up to date"
sign_out
picture sign-out-en
key 36
wait_for "it does not sign out" is_state signed_out
wait_for "it does not offer to sign in again" shows "With your account on your own server."
no_syncs || fail "it syncs without a login"
is_same || fail "the files are not here any more"

say "Signed out in the Terminal, and signed in again in the app"
sleep $((31 - $(date +%s) % 30))
printf '%s\n%s\n' "$password" "$(code)" | "$lagune" login http://127.0.0.1:4850 ada mac
wait_for "no window for the folder" shows "What is in it already is uploaded"
key 36
wait_for "it does not sync" says "Up to date"
"$lagune" sign-out
wait_for "nobody sees that it is signed out" says "Not signed in"
open "$app"
wait_for "no window" shows "With your account on your own server."
sign_in "$password"
wait_for "nobody asks for the code" shows "Enter the code"
new_code
# It may be another account, so the folder from before does not count.
wait_for "nobody asks for the folder" shows "What is in it already is uploaded"
key 36
wait_for "it does not sync after signing in again" says "Up to date"

say "Signed out by another computer, and a wrong password after that"
number=$(sed -n 2p ~/.local/state/lagune/login)
echo "$password" | other sign-out "$number"
wait_for "nobody sees that it is signed out" says "Lagune needs you"
open "$app"
wait_for "no window" shows "This Mac was signed out"
sign_in "a wrong one"
wait_for "a wrong password is not named" shows "password is wrong"
type "$password"
press
wait_for "nobody asks for the code" shows "Enter the code"
new_code
wait_for "nobody asks for the folder" shows "What is in it already is uploaded"

say "A folder that does not work, a server that is gone for ever, and a login that is damaged"
osascript -e 'tell application "Lagune" to quit'
wait_for "the app does not end" eval '! pgrep -x Lagune'
defaults write de.lucakammerer.lagune folder "$HOME"
start de
wait_for "nobody sees that it does not work" says "braucht dich"
open "$app"
wait_for "it does not say why" shows "was sich Lagune selbst merkt"
picture unfit-de
kill "$server_process"
name=$(sed -n 's/^keychain //p' ~/.local/state/lagune/login)
choose "Diesen Mac abmelden …"
wait_for "it does not ask" ui "get button \"Abmelden\" of sheet 1 of window \"Lagune\""
key 36
wait_for "it does not offer to sign out anyway" ui "get button \"Trotzdem abmelden\" of sheet 1 of window \"Lagune\""
picture still-signed-in-de
ui "click button \"Trotzdem abmelden\" of sheet 1 of window \"Lagune\""
wait_for "it does not sign out anyway" is_state signed_out
! security find-generic-password -s Lagune -a "$name" > /dev/null 2>&1 || fail "the token is still in the keychain"
echo "?" > ~/.local/state/lagune/login
wait_for "nobody sees that the login is damaged" shows "ist beschädigt"
picture damaged-de
choose "Diesen Mac abmelden …"
wait_for "it does not ask" ui "get button \"Abmelden\" of sheet 1 of window \"Lagune\""
key 36
wait_for "it does not sign out" is_state signed_out

say "Everything works"
