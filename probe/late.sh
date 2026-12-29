line=4851
source "$(dirname "$0")/lib.sh"
ready
say "U1: a sign-out that the server only does later"
open "$app"; try_for 20 has_window
kill -STOP $server_pid; ask_sign_out; try_for 45 eval 'sheet | grep -q "still signed in"' ; result "U1 says: $(sheet)"
key 36; sleep 1; kill -CONT $server_pid; follow "U1 the server goes on" 30
shot U1; result "U1 window: $(texts | tr '\n' '|' | cut -c1-260) devices: $(devices)"
say "U2: a sign-in without an answer"
mode hold; sign_in_as localhost:4851; from=$SECONDS
try_for 60 eval 'texts | grep -q "does not answer"'; result "U2 after $((SECONDS - from)) s: $(texts | tr '\n' '|' | cut -c1-400)"; shot U2
result "U2 devices: $(devices) files: $(ls "$state" | tr '\n' ' ') entries in the keychain: $(security dump-keychain 2> /dev/null | grep -c '"svce"<blob>="Lagune"')"
mode pass; press; try_for 30 shows "What is in it already"; result "U2 again: $(texts | tr '\n' '|' | cut -c1-120) devices: $(devices)"
key 36; try_for 60 says "Up to date"; result "U2 $(label)"
say "U3: another clock"
for by in 3600 -3600; do
  sudo date -f %s $(($(date +%s) + by)) > /dev/null; seen=""
  for _ in $(seq 40); do seen="$seen$(label)|"; sleep 0.7; done
  result "U3 clock by $by s: $(tr '|' '\n' <<< "$seen" | sort | uniq -c | tr '\n' ' ')"
done
say "U4: what lagune knows is damaged, but not its login"
osascript -e 'tell application "Lagune" to quit'; try_for 20 eval '! pgrep -x Lagune'
data=$(ls "${state:?}"/*.sqlite | tail -1)
sqlite3 "$data" "PRAGMA wal_checkpoint(TRUNCATE)" > /dev/null
printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' | dd of="$data" conv=notrunc 2> /dev/null
start de; sleep 10; open "$app"; sleep 2; shot U4; result "U4 $(label) | $(texts | tr '\n' '|' | cut -c1-300)"
say "U5: a damaged login, and what is left after the sign-out"
osascript -e 'tell application "Lagune" to quit'; try_for 20 eval '! pgrep -x Lagune'
name=$(sed -n 3p "$state/login" | cut -d' ' -f2); echo damaged > "$state/login"
start en; try_for 30 says "needs you"; open "$app"; sleep 2; result "U5 $(texts | tr '\n' '|' | cut -c1-260)"
ask_sign_out; try_for 20 state_is signed_out; sleep 3; shot U5
result "U5 after the sign-out: $(texts | tr '\n' '|' | cut -c1-200) sheet: $(sheet)"
result "U5 the token is in the keychain: $(security find-generic-password -s Lagune -a "$name" > /dev/null 2>&1 && echo yes || echo no), devices: $(devices)"
finish
