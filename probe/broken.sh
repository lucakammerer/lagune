source "$(dirname "$0")/lib.sh"
ready
say "I: the answer to status is missing"
cp "$state/login" "$work/login"; echo damaged > "$state/login"
kill -9 "$(syncs)"; sleep 20
result "I1 damaged login, no sync: syncs=$(count) label=$(label) status=$(json 2>&1 | cut -c1-120)"
osascript -e 'tell application "Lagune" to quit'; try_for 20 eval '! pgrep -x Lagune'
start en; sleep 10; shot I-start-with-damaged-login
result "I2 started with it: label=$(label) window=$(has_window 2>&1 | cut -c1-60)"
open "$app"; sleep 3; shot I-window; result "I3 its window: $(texts | tr '\n' '|' | cut -c1-200)"
cp "$work/login" "$state/login"; try_for 60 says "Up to date"
mv "$lagune" "$lagune.away"; kill -9 "$(syncs)" || pkill -9 -f lagune.away; sleep 20
result "I4 the program is gone: syncs=$(count) label=$(label)"
mv "$lagune.away" "$lagune"; try_for 60 eval '[ "$(count)" -eq 1 ]'; result "I5 it is back: syncs=$(count)"

say "J: a folder that can never work"
osascript -e 'tell application "Lagune" to quit'; try_for 20 eval '! pgrep -x Lagune'
defaults write de.lucakammerer.lagune folder "$HOME"; start de; sleep 10; open "$app"; sleep 2; shot J-home
result "J the home folder: $(label) | $(texts | tr '\n' '|' | cut -c1-300)"
result "J buttons: $(ui 'get name of every button of group 1 of window "Lagune"' 2>&1)"
finish
