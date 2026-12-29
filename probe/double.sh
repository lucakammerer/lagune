source "$(dirname "$0")/lib.sh"
ready
stop() { osascript -e 'tell application "Lagune" to quit'; try_for 20 eval '! pgrep -x Lagune'; }
stop
hdiutil attach -nobrowse -readonly -mountpoint "$work/volume" "$dmg" > /dev/null
say "P: first the one in the image, then the installed one"
open "$work/volume/Lagune.app"; sleep 6; open "$app"; sleep 6
result "P $(ps -axo command | grep '[M]acOS/Lagune' | sed "s|$work||" | tr '\n' '|') syncs=$(count)"
stop
one() { "$app/Contents/MacOS/Lagune" & }
two() { "$work/volume/Lagune.app/Contents/MacOS/Lagune" & }
look() { sleep 8; result "$1 apps=$(pgrep -x Lagune | wc -l | tr -d ' ') syncs=$(count)"; pkill -9 -x Lagune; sleep 2; }
say "Q: alone, at the same time, and one after the other"
for i in 1 2 3; do one; look "Q alone, installed:"; two; look "Q alone, image:"; done
for i in 1 2 3; do open -n "$app"; look "Q alone, with open:"; done
for i in 1 2 3; do one; two; look "Q together:"; done
for i in 1 2 3; do open -n "$app"; open -n "$work/volume/Lagune.app"; look "Q together, with open:"; done
for wait in 0.3 0.6 1 2 4; do one; sleep $wait; two; look "Q $wait s apart:"; done
finish
