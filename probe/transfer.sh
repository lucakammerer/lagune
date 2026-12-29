source "$(dirname "$0")/lib.sh"
ready
say "M: sign out during a long transfer"
head -c 1500000000 /dev/urandom > ~/Lagune/big.bin; try_for 30 says "left"; result "M1 $(label)"
menu; type Sign; key 36; try_for 20 ui 'get button "Sign out" of sheet 1 of window "Lagune"'; key 36
try_for 30 state_is signed_out && result "M2 signed out, syncs=$(count), file=$(stat -f %z ~/Lagune/big.bin)" || result "M2 NOT signed out: $(json | cut -c1-100)"
rm ~/Lagune/big.bin

say "N: certificates and addresses in the app"
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$work/key" -out "$work/cert" -days 2 -subj /CN=localhost 2> /dev/null
python3 - "$work/cert" "$work/key" <<'PY' &
import http.server, ssl, sys
server = http.server.HTTPServer(("127.0.0.1", 8443), http.server.SimpleHTTPRequestHandler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); context.load_cert_chain(sys.argv[1], sys.argv[2])
server.socket = context.wrap_socket(server.socket, server_side=True); server.serve_forever()
PY
address=$(ipconfig getifaddr en0); echo "own address $address"
sudo sh -c "echo '$address localhost.example.test' >> /etc/hosts"
# Whatever arrives here was sent in the clear.
nc -lk "$address" 4999 > "$work/heard" 2>&1 &
sleep 2
for url in "https://localhost:8443" "http://$address:4999" "http://localhost.example.test:4999" "https://localhost:1" "https://no such.example" "https://example.com" "ftp://localhost"; do
  answer=$(echo "$password" | XDG_STATE_HOME=$work/try "$lagune" login "$url" ada x --json 2> /dev/null)
  result "N $url -> $answer"
done
result "N bytes in the clear: $(stat -f %z "$work/heard")"
open "$app"; try_for 20 has_window; sleep 1; ui "set frontmost to true"; sleep 1
type "https://localhost:8443"; key 48; type ada; key 48; type "$password"; key 36; sleep 8; shot N-wrong-certificate
result "N app: $(texts | tr '\n' '|' | cut -c1-260)"
finish
