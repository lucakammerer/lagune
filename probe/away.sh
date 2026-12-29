source "$(dirname "$0")/lib.sh"
ready
say "K: sign out while the server is gone"
kill -9 $server_pid; try_for 60 says "No connection"; result "K0 $(label)"
menu; type Sign; key 36; try_for 20 ui 'get button "Sign out" of sheet 1 of window "Lagune"'; key 36; sleep 6
shot K-sign-out-without-server
result "K1 $(ui 'get value of every static text of sheet 1 of window "Lagune"' 2>&1) syncs=$(count)"
key 36; sleep 3; begin_server; try_for 60 says "Up to date"; result "K2 server back: $(label) syncs=$(count)"

say "L: sign out while the server does not answer, but its computer does"
kill -STOP $server_pid
menu; type Sign; key 36; try_for 20 ui 'get button "Sign out" of sheet 1 of window "Lagune"'; key 36
for i in 10 60 120; do sleep $((i == 10 ? 10 : i == 60 ? 50 : 60)); result "L after $i s: syncs=$(count) label=$(label) sign-out=$(pgrep -f 'lagune sign-out' | wc -l | tr -d ' ') sheet=$(ui 'get value of every static text of sheet 1 of window "Lagune"' 2>&1 | cut -c1-80)"; done
shot L-hangs
kill -CONT $server_pid; sleep 5; result "L server goes on: $(label) $(json | cut -c1-60)"

finish
