source "$(dirname "$0")/lib.sh"
install
for part in logins codes; do python3 "$root/probe/hang.py" "$lagune" "$server" $part; done
