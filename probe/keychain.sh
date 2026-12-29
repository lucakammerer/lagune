source "$(dirname "$0")/lib.sh"
ready
osascript -e 'tell application "Lagune" to quit'; try_for 20 eval '! pgrep -x Lagune'
say "R: a new build of the program and the keychain"
lipo "$lagune" -thin "$(uname -m)" -output "$work/thin"
before=$(codesign -dvvv "$lagune" 2>&1 | grep ^CDHash=)
perl -pi -e 's/usage: lagune login/usage: Lagune login/' "$work/thin"
rm "$lagune"; cp "$work/thin" "$lagune"
codesign --force --options runtime --sign - --identifier de.lucakammerer.lagune.sync "$lagune"
codesign --force --options runtime --sign - "$app"; codesign --verify --deep --strict "$app"; echo "verify $?"
result "R0 another program: $before $(codesign -dvvv "$lagune" 2>&1 | grep ^CDHash=)"
result "R0 it runs: $(json | cut -c1-40)"
start en; sleep 12; shot R-asks
result "R1 update: syncs=$(count) label=$(label)"
key 53; sleep 3; shot R-after-escape; key 53; sleep 5
result "R2 after a no: syncs=$(count) label=$(label)"
sleep 40; shot R-later; result "R3 40 s later: syncs=$(count) label=$(label) processes=$(pgrep -f 'lagune sync' | wc -l | tr -d ' ')"
finish
