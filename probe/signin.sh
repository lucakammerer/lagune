source "$(dirname "$0")/lib.sh"
ready
say "A: signed out in the Terminal, then signed in in the app"
"$lagune" sign-out
try_for 30 says "Not signed in"; label
open "$app"; try_for 20 has_window; sleep 1
ui "set frontmost to true"; sleep 1
type "localhost:4850"; key 48; type ada; key 48; type "$password"; key 36
try_for 30 state_is stopped || true
sleep 45
shot A-after-sign-in
result "A after 45 s: syncs=$(count) label=$(label) state=$(json | cut -c1-160)"
result "A window: $(texts | tr '\n' '|' | cut -c1-300)"
echo new > ~/Lagune/A.txt; sleep 15
[ -e "$work/there/A.txt" ] && result "A a new file arrives" || result "A a new file does NOT arrive"
result "A restart of the app: $(pkill -x Lagune; sleep 5; start en; sleep 15; echo "syncs=$(count) $(label)")"

say "B: signed out by another device, then a wrong password in the app"
try_for 60 says "Up to date"
sleep 35 # The server counts tries.
number=$(sed -n 2p "$state/login")
echo "$password" | other sign-out "$number"
try_for 60 says "needs you"; label
open "$app"; try_for 20 has_window; sleep 2
result "B before: $(texts | tr '\n' '|' | cut -c1-300)"
ui "set frontmost to true"; sleep 1
type "localhost:4850"; key 48; type ada; key 48; type "a wrong one"; shot B-filled; key 36
sleep 12
shot B-after-wrong-password
result "B after a wrong password: $(texts | tr '\n' '|' | cut -c1-300)"
shows "account or the password is wrong" && result "B the error is shown" || result "B the error is NOT shown"
shows ada && result "B the form keeps the account" || result "B the form LOST the account"

say "C: the same as B for a second factor: the first try asks for the code"
sqlite3 "$work/server/accounts.sqlite" "INSERT INTO second_factors SELECT id, zeroblob(20), 0 FROM accounts"
defaults delete de.lucakammerer.lagune folder
pkill -x Lagune; sleep 3
code() { python3 -c '
import hashlib, hmac, time
digest = hmac.digest(bytes(20), (int(time.time()) // 30).to_bytes(8, "big"), "sha1")
start = digest[-1] & 15
print(f"{(int.from_bytes(digest[start:start + 4], "big") & 0x7fffffff) % 10**6:06}")'; }
rm -f "$state/login"
printf '%s\n%s\n' "$password" "$(code)" | "$lagune" login http://127.0.0.1:4850 ada mac2
defaults write de.lucakammerer.lagune folder "$HOME/Lagune"
start en; try_for 60 says "Up to date"
echo "$password" | other sign-out "$(sed -n 2p "$state/login")"
try_for 60 says "needs you"
open "$app"; try_for 20 has_window; sleep 2
ui "set frontmost to true"; sleep 1
type "localhost:4850"; key 48; type ada; key 48; type "$password"; key 36
sleep 12; shot C-after-password
result "C after the right password: $(texts | tr '\n' '|' | cut -c1-300)"
shows "code from the app" && result "C it asks for the code" || result "C it does NOT ask for the code"
finish
