source "$(dirname "$0")/lib.sh"
ready
say "G: another sync in the Terminal"
osascript -e 'tell application "Lagune" to quit'; try_for 20 eval '! pgrep -x Lagune'
"$lagune" sync ~/Lagune 2> /dev/null & terminal=$!
sleep 5; start en; sleep 12
result "G1 beside the one in the Terminal: syncs=$(count) label=$(label)"
kill $terminal; sleep 5
result "G2 5 s after its end: syncs=$(count) label=$(label)"
for i in $(seq 70); do [ "$(count)" -ge 1 ] && break; sleep 1; done; result "G3 the app took over after $((i + 5)) s"
try_for 60 says "Up to date"

say "H: kill -9 and SIGSTOP of both, in every order"
for order in "KILL sync STOP app" "STOP app KILL sync" "STOP sync KILL app" "KILL app KILL sync" "STOP sync STOP app KILL sync"; do
  set -- $order
  while [ $# -gt 0 ]; do
    case $2 in sync) pid=$(syncs);; app) pid=$(pgrep -x Lagune);; esac
    kill -$1 $pid; shift 2
  done
  sleep 4; left=$(count)
  kill -CONT $(pgrep -x Lagune) $(syncs) 2> /dev/null; sleep 2
  pgrep -x Lagune > /dev/null || start en
  try_for 90 says "Up to date" && sleep 3
  result "H [$order] while stopped syncs=$left, afterwards app=$(pgrep -x Lagune | wc -l | tr -d ' ') syncs=$(count) $(label)"
done

finish
