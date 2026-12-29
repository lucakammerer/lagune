source "$(dirname "$0")/lib.sh"
ready
say "Rights and secrets"
result "rights: $(stat -f '%Sp %N' "$state" "$state"/* | sed "s|$HOME||" | tr '\n' ' ')"
ps -axww -o command | grep -i '[l]agune' > "$out/ps.txt"
result "password in the list of processes: $(grep -c "$password" "$out/ps.txt")"
# Another program has to ask. The question is on the screen until this gives up.
security find-generic-password -s Lagune -w > "$work/token" 2>&1 & asks=$!
sleep 6; shot another-program-asks; if kill $asks 2> /dev/null; then result "another program gets the token only after a question"; else result "another program: exit without a question, $(wc -c < "$work/token") bytes"; fi
sleep 1; key 53; sleep 1
result "open files of the app: $(lsof -p "$(pgrep -x Lagune)" | wc -l | tr -d ' ')"

say "D: pause and go on, as fast as possible"
open "$app"; try_for 20 has_window; sleep 1
for i in $(seq 25); do
  osascript -e 'tell application "System Events" to tell process "Lagune" to click (first button of (get entire contents of window "Lagune") whose name is "Pause" or name is "Resume")' > /dev/null 2>&1 \
  || osascript -e 'tell application "System Events" to tell process "Lagune"
    repeat with part in (get entire contents of window "Lagune")
      try
        if name of part is "Pause" or name of part is "Resume" then
          click part
          exit repeat
        end if
      end try
    end repeat
  end tell' > /dev/null 2>&1
done
sleep 6
paused=no; [ -e "$state/paused" ] && paused=yes
result "D syncs=$(count) paused=$paused label=$(label)"
"$lagune" resume; try_for 30 says "Up to date"

say "E: sync stands still"
pid=$(syncs); kill -STOP "$pid"; echo E > ~/Lagune/E.txt; sleep 60
result "E lagune stopped for 60 s, a new file waits: label=$(label) age=$(json | plutil -extract age raw -)"
say "F: quit while it stands still"
began=$SECONDS; osascript -e 'tell application "Lagune" to quit' & sleep 1
result "F1 one second after quit: app=$(pgrep -x Lagune | wc -l | tr -d ' ')"
open "$app"; echo "open again: $?"
try_for 20 eval '! pgrep -x Lagune' ; result "F2 the first one ended after $((SECONDS - began)) s, syncs=$(count)"
sleep 8; result "F3 8 s later: app=$(pgrep -x Lagune | wc -l | tr -d ' ') syncs=$(count)"
pgrep -x Lagune > /dev/null || start en; try_for 60 says "Up to date"

result "open files of the app at the end: $(lsof -p "$(pgrep -x Lagune)" | wc -l | tr -d ' ')"
finish
