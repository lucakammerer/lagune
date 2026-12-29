line=4851
source "$(dirname "$0")/lib.sh"
ready
say "S1: the server takes everything and never answers"
mode hold; echo waits > ~/Lagune/waits.txt
follow "S1 no answer" 280
open "$app"; try_for 20 has_window; sleep 1; shot S1-stuck; result "S1 window: $(texts | tr '\n' '|' | cut -c1-260)"
press; follow "S1 after Try now" 280
mode pass; follow "S1 it answers again" 30; result "S1 arrived: $(ls "$work/there" | tr '\n' ' ')"
say "S2: the same, but /health says 503"
mode hold-503; echo waits > ~/Lagune/waits2.txt; follow "S2 no answer, 503" 280; mode pass; try_for 60 says "Up to date"
finish
