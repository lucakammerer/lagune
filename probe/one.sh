source "$(dirname "$0")/lib.sh"
ready
volume=$work/volume
hdiutil attach -nobrowse -readonly -mountpoint "$volume" "$dmg" > /dev/null
quit() { osascript -e 'tell application "Lagune" to quit' > /dev/null 2>&1; }
gone() { pkill -CONT -x Lagune; pkill -9 -x Lagune; try_for 20 eval '! pgrep -x Lagune'; try_for 20 eval '! syncs'; }
say "V1: the lock, and who has it"
app_pid=$(pgrep -x Lagune)
result "V1 the app has it: $(lsof -p "$app_pid" | grep -c 'Application Support/Lagune$'), lagune has it: $(lsof -p "$(syncs)" | grep -c 'Application Support/Lagune$')"
kill -STOP "$(syncs)"; kill -9 "$app_pid"; sleep 1; start en; sleep 6; result "V1 killed while lagune stands still, started again: apps=$(apps)"; pkill -CONT -f Helpers/lagune; try_for 90 says "Up to date"; result "V1 later: $(label) syncs=$(count)"
say "V2: quit, and open it at once"
for new in "" -n; do for wait in 0 0.02 0.05 0.08 0.12 0.16 0.2 0.3 0.5 0.8; do
  got=""
  for _ in 1 2 3 4; do
    [ "$(apps)" -ge 1 ] || start en; try_for 30 says "Up to date"
    quit & sleep $wait; open $new "$app" 2> "$work/open"; code=$?; wait $!; sleep 5; got="$got $(apps)$([ $code = 0 ] || echo "(open: $code)")"
  done
  result "V2 open $new $wait s after quit, apps 5 s later:$got"
done; done
say "V3: the other one hangs"
gone; start en; try_for 30 says "Up to date"; kill -STOP "$(pgrep -x Lagune)"
(open -n "$app") & sleep 15; result "V3 a second one beside one that stands still, after 15 s: apps=$(apps)"; sleep 60; result "V3 after 75 s: apps=$(apps)"; shot V3
gone
say "V4: the one in the image hangs, or asks something"
open "$volume/Lagune.app"; try_for 30 says "Up to date"; kill -STOP "$(pgrep -x Lagune)"; open "$app"; for s in 5 15; do sleep $((s == 5 ? 5 : 10)); result "V4 image stands still, after $s s: apps=$(apps)"; done; gone
open "$volume/Lagune.app" --args -AppleLanguages "(en)"; try_for 30 says "Up to date"; menu; type Sign; key 36; try_for 20 ui 'get button "Sign out" of sheet 1 of window "Lagune"'
open "$app"; sleep 15; result "V4 image asks whether to sign out, after 15 s: apps=$(apps) $(ps -axo command | grep '[M]acOS/Lagune' | sed "s|$work||" | tr '\n' '|')"; shot V4-sheet; gone
folder=$(defaults read de.lucakammerer.lagune folder); defaults delete de.lucakammerer.lagune folder
mkdir "$work/kept"; mv "${state:?}"/*.status "$work/kept"
open "$volume/Lagune.app" --args -AppleLanguages "(en)"; try_for 30 has_window; (press > /dev/null 2>&1 &); sleep 4; result "V4 windows: $(ui 'count windows')"
open "$app"; sleep 15; result "V4 image shows the dialog for a folder, after 15 s: apps=$(apps) $(ps -axo command | grep '[M]acOS/Lagune' | sed "s|$work||" | tr '\n' '|')"; shot V4-dialog; gone
defaults write de.lucakammerer.lagune folder "$folder"
say "V5: three at once"
for _ in 1 2 3 4 5 6; do open -n "$volume/Lagune.app"; open -n "$app"; open -n "$app"; sleep 12; result "V5 apps=$(apps) $(ps -axo command | grep '[M]acOS/Lagune' | sed "s|$work||" | tr '\n' '|') syncs=$(count)"; gone; done
say "V6: no place for the lock"
support="$HOME/Library/Application Support"
mv "${support:?}/Lagune" "$work/kept/"; echo > "$support/Lagune"; start en; sleep 6; result "V6 a file in its place: apps=$(apps) $(label)"; gone; mv "${support:?}/Lagune" "$work/kept/file"
mkdir "$support/Lagune"; chmod 0 "$support/Lagune"; start en; sleep 6; result "V6 nobody may open it: apps=$(apps) $(label)"; open -n "$app"; sleep 6; result "V6 a second one then: apps=$(apps)"; gone; chmod 700 "$support/Lagune"
finish
