#!/bin/bash
# Builds the image and tries it as it runs on the platform: with compose.yaml, behind the same proxy with the
# same settings. Needs Docker, curl and jq, and port 8443.
set -euo pipefail
cd "$(dirname "$0")"
export CLOUD_VERSION=test COMPOSE_PROJECT_NAME=cloud-test
image=ghcr.io/lucakammerer/cloud-rust:$CLOUD_VERSION
url=https://localhost:8443
work=$(mktemp -d)
PLATFORM_PASSWORD=$(openssl rand -hex 16)
export PLATFORM_PASSWORD

fail() { echo "FAILED: $*" >&2; exit 1; }
is() { [ "$2" = "$3" ] || fail "$1: $2 instead of $3"; echo "ok: $1"; }

# What the platform adds: the proxy, with its command, and the labels.
cat > "$work/proxy.yaml" <<'YAML'
services:
  cloud:
    labels:
      traefik.enable: "true"
      traefik.http.routers.cloud.rule: Host(`localhost`)
      traefik.http.routers.cloud.entrypoints: https
      traefik.http.routers.cloud.tls: "true"
      traefik.http.routers.cloud.middlewares: gzip
      traefik.http.middlewares.gzip.compress: "true"
      traefik.http.services.cloud.loadbalancer.server.port: "8000"
  proxy:
    image: traefik:v3.8
    command:
      - --entrypoints.https.address=:443
      - --entrypoints.https.http.encodequerysemicolons=true
      - --providers.docker=true
      - --providers.docker.exposedbydefault=false
    ports:
      - 127.0.0.1:8443:443
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock:ro
YAML
compose() { docker compose -f compose.yaml -f "$work/proxy.yaml" "$@"; }
trap 'code=$?; [ $code = 0 ] || compose logs --tail 40 || true; compose down -v > /dev/null 2>&1; rm -r "$work"' EXIT

ask() { curl -sk --max-time 60 -H 'sec-fetch-site: same-origin' -H 'cloud-account: ada' -b "$work/cookies" "$@"; }
status() { ask -o /dev/null -w '%{http_code}' "$@"; }
sign_in() {
  jq -n --arg password "$1" '{name: "ada", password: $password, device: "Test"}' |
    status -c "$work/cookies" -H 'content-type: application/json' --data-binary @- "${@:2}" "$url/web/login"
}
# When the proxy knows the container too.
start() {
  compose up --wait --wait-timeout 90 > /dev/null 2>&1 || fail "it does not get healthy"
  for _ in $(seq 40); do [ "$(status "$url/health")" = 200 ] && return; sleep 0.5; done
  fail "the proxy does not reach it"
}

docker build --progress plain --tag "$image" . > "$work/build" 2>&1 || { tail -80 "$work/build"; fail "no image"; }
echo "built after $SECONDS s"
echo "size: $(docker image inspect -f '{{.Size}}' "$image") bytes"
is "not root" "$(docker image inspect -f '{{.Config.User}}' "$image" | grep -cE '^(0|root)?(:|$)' || true)" 0
[ -z "$(docker compose -f compose.yaml config --format json | jq -r '.services[].ports // empty')" ] ||
  fail "compose.yaml publishes a port"

for password in "" "too short"; do
  code=0
  answer=$(docker run --rm -e CLOUD_ACCOUNT=ada -e CLOUD_PASSWORD="$password" "$image" 2>&1) || code=$?
  is "refuses the password '$password'" "$code $answer" \
    "1 CLOUD_PASSWORD is missing or has less than 16 characters"
done

start
echo "ok: healthy with an empty volume"

# From the source, so that a new route cannot be forgotten. The other method is 405.
routes=$(grep -oE '"/web/[a-z]+[^"]*"' crates/server/src/web.rs | tr -d '"' | sort -u)
[ "$(wc -l <<< "$routes")" -ge 5 ] || fail "found no routes in web.rs"
for route in $routes; do
  [ "$route" != /web/login ] || continue
  route=${route//\{*\}/00000000000000000000000000000000}
  answers=$(for method in GET POST; do status -X "$method" "$url$route"; echo; done | sort -u | tr '\n' ' ')
  is "$route without a session" "$answers" "401 405 "
done
is "a page of somebody else" "$(curl -sk -o /dev/null -w '%{http_code}' "$url/web/deleted")" 403

is "signs in" "$(sign_in "$PLATFORM_PASSWORD")" 200
root=00000000000000000000000000000000
names() { ask "$url/web/folder/$root" | jq -r '[.entries[].name] | sort | join(" ")'; }
is "made-up files" "$(names)" "Fotos Notizen Reisen Rezepte Studium Willkommen.txt"
is "deleted files" "$(ask "$url/web/deleted" | jq '.files | length')" 2
id() { ask "$url/web/folder/$1" | jq -r --arg name "$2" '.entries[] | select(.name == $name) | .id'; }
list=$(id "$(id "$(id $root Reisen)" "Lissabon 2027")" Packliste.txt)
is "earlier versions" "$(ask "$url/web/versions/$list" | jq '.versions | length')" 3

new=$(openssl rand -hex 16)
head -c 20000000 /dev/urandom > "$work/file"
place=$(jq -nc --arg id "$new" --arg parent $root '{id: $id, parent: $parent, name: "neu.bin"}')
is "uploads 20 MB" "$(status -H "cloud-file: $place" --data-binary "@$work/file" "$url/web/upload")" 200
is_there() { ask "$url/web/file/$new" | cmp - "$work/file" || fail "$1"; echo "ok: $1"; }
is_there "downloads it"
echo "memory: $(docker stats --no-stream --format '{{.MemUsage}}' cloud-test-cloud-1)"

before=$SECONDS
compose restart cloud > /dev/null 2>&1
[ $((SECONDS - before)) -lt 8 ] || fail "it does not stop"
start
is_there "the same after a restart, with the same session"
all=$(names)
compose down > /dev/null 2>&1
good=$PLATFORM_PASSWORD
PLATFORM_PASSWORD=another-password-than-before
start
is_there "the same in a new container"
is "nothing is made twice" "$(names)" "$all"
is "a password that was changed later does not count" "$(sign_in "$PLATFORM_PASSWORD")" 401
PLATFORM_PASSWORD=$good

# As in the deployment notes.
compose down > /dev/null 2>&1
volume=cloud-test_cloud-data
docker run --rm -v $volume:/data:ro -v "$work":/backup alpine:3.24 tar czf /backup/cloud.tar.gz -C /data .
look='tar tzf /backup/cloud.tar.gz > /tmp/list && grep -qx ./cloud/accounts.sqlite /tmp/list'
back() { docker run --rm -v $volume:/data -v "$work":/backup alpine:3.24 sh -c "$look && rm -rf /data/* && tar xzpf /backup/cloud.tar.gz -C /data"; }
mv "$work/cloud.tar.gz" "$work/good"
head -c 100000 "$work/good" > "$work/cloud.tar.gz"
if back 2> /dev/null; then fail "it takes half a backup"; fi
mv "$work/good" "$work/cloud.tar.gz"
back
start
is_there "the same from a backup"

# A new server has forgotten the tries. The visitor claims another address each time.
tries=0
while code=$(sign_in "wrong $tries" -H "x-forwarded-for: 198.51.100.$tries"); [ "$code" = 401 ]; do
  tries=$((tries + 1))
  [ $tries -lt 30 ] || break
done
is "wrong passwords" "$tries, then $code" "10, then 429"
is "the right one after them" "$(sign_in "$good")" 429
other=$(compose exec -T proxy wget -S -O /dev/null --no-check-certificate --header 'host: localhost' \
  --header 'sec-fetch-site: same-origin' --header 'content-type: application/json' \
  --post-data '{"name":"ada","password":"wrong","device":"x"}' https://127.0.0.1/web/login 2>&1 || true)
is "somebody else meanwhile" "$(grep -oE 'HTTP/1.1 [0-9]+' <<< "$other" | tail -1)" "HTTP/1.1 401"

{ compose logs; compose top; docker history --no-trunc "$image"; } > "$work/seen" 2>&1
! grep -qF "$good" "$work/seen" || fail "the password can be read"
echo "ok: the password is in no log, process list or layer"
echo "green after $SECONDS s"
