#!/bin/bash
# Builds the image and the program, and tries both as the documents say: every command is taken out of README.md,
# docs/self-hosting.md and the website and run literally. `./image.sh published` builds nothing and only starts what
# ghcr.io has. Needs Linux, Docker, curl, jq and Python, the ports 443, 8000, 8001 and 8002, and no container or volume
# called `lagune`, because those of the documents have that name.
set -euo pipefail
cd "$(dirname "$0")"
here=$PWD
image=ghcr.io/lucakammerer/lagune
root=00000000000000000000000000000000
# `block` finds the one that begins with this.
start_command='docker run -d'

fail() { echo "FAILED: $*" >&2; exit 1; }
is() { [ "$2" = "$3" ] || fail "$1: $2 instead of $3"; echo "ok: $1"; }
block() { python3 "$here/.github/block.py" "$here/$1" "$2"; }

for kind in container volume; do
  ! docker "$kind" inspect lagune > /dev/null 2>&1 || fail "there is a $kind called lagune, and this would delete it"
done
work=$(mktemp -d)
others=()
clean() {
  docker rm -fv lagune lagune-site "${others[@]}" > /dev/null 2>&1 || true
  docker volume rm -f lagune lagune-site > /dev/null 2>&1 || true
}
# shellcheck disable=SC2154
trap 'code=$?; set +e; [ $code = 0 ] || for it in lagune lagune-site "${others[@]}"; do docker logs --tail 40 "$it"; done
  jobs -p | xargs -r kill 2> /dev/null; clean; rm -rf "$work"' EXIT

# A browser with the page of $url. $account and $jar say who it is.
url=http://localhost:8000 account='' jar=$work/cookies to=()
ask() { curl -sk --max-time 60 "${to[@]}" -H 'sec-fetch-site: same-origin' -H "lagune-account: $account" -b "$jar" "$@"; }
status() { ask -o /dev/null -w '%{http_code}' "$@"; }
sign_in() {
  jq -n --arg name "$account" --arg password "$1" '{name: $name, password: $password, device: "Test"}' |
    status -c "$jar" -H 'content-type: application/json' --data-binary @- "${@:2}" "$url/web/login"
}
names() { ask "$url/web/folder/$root" | jq -r '[.entries[].name] | sort | join(" ")'; }
# upload <base> <file> <name>: the status. The id is in $id.
upload() {
  id=$(openssl rand -hex 16)
  local place
  place=$(jq -nc --arg id "$id" --arg parent $root --arg name "$3" '{id: $id, parent: $parent, name: $name}')
  code=$(status -H "lagune-file: $place" --data-binary "@$2" "$url$1web/upload")
}
healthy() {
  for _ in $(seq 180); do
    case $(docker inspect -f '{{.State.Status}} {{.State.Health.Status}}' "$1") in
      "running healthy") return ;;
      exited*) break ;;
    esac
    sleep 0.5
  done
  fail "$1 does not get healthy"
}
# The value of a variable in the container.
variable() { docker inspect -f '{{range .Config.Env}}{{println .}}{{end}}' lagune | sed -n "s/^$1=//p"; }

if [ "${1:-}" = published ]; then
  docker pull -q $image
else
  build() {
    docker build --progress plain "$@" . > "$work/build" 2>&1 || { tail -80 "$work/build"; fail "docker build $*"; }
  }
  # latest.sh asks for it.
  build --tag $image --label "org.opencontainers.image.revision=$(git rev-parse HEAD)"
  build --target program --output "type=local,dest=$work/bin"
  echo "built after $SECONDS s"
fi
echo "size: $(docker image inspect -f '{{.Size}}' $image) bytes, $(docker image inspect -f '{{.Architecture}}' $image)"
is "not root" "$(docker image inspect -f '{{.Config.User}}' $image | grep -cE '^(0|root)?(:|$)' || true)" 0

# The one of README.md is the last, and goes on running.
for file in web/site/index.html web/site/en.html docs/self-hosting.md README.md; do
  clean
  command=$(block "$file" "$start_command")
  bash -ec "$command" > /dev/null
  healthy lagune
  account=$(variable LAGUNE_ACCOUNT) password=$(variable LAGUNE_PASSWORD)
  is "the command of $file, and signing in" "$(sign_in "$password")" 200
done
is "the page is the app" "$(ask $url/ | grep -oP 'id="start">\K[^<]*' | jq -c '[.demo, .account]')" "[false,\"$account\"]"
is "a new account is empty" "$(names)" ""

head -c 20000000 /dev/urandom > "$work/file"
upload / "$work/file" big.bin
file=$id
is "uploads 20 MB" "$code" 200
is_there() { ask "$url/web/file/$file" | cmp - "$work/file" || fail "$1"; echo "ok: $1"; }
is_there "downloads it"
update=$(block docs/self-hosting.md 'docker pull')
# Without `published` there is nothing newer yet, or it is not from here.
[ "${1:-}" = published ] || update=$(grep -v '^docker pull' <<< "$update")
bash -ec "$update" > /dev/null
bash -ec "$command" > /dev/null
healthy lagune
is_there "the same after an update, with the same session"
[ "${1:-}" != published ] || exit 0

echo "--- start"
is "/app leads to it" "$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' $url/app | cut -d' ' -f2)" "$url/"
for path in /demo/ /demo/web/folder/$root /datenschutz /en /site/index.html; do
  is "no $path" "$(status "$url$path")" 404
done
is "somebody without a session learns nothing" \
  "$(curl -s $url/ | grep -oP 'id="start">\K[^<]*' | jq -c '[.demo, .account, .root, .folders]')" "[false,null,null,null]"
# From the source, so that a new route cannot be forgotten. The other method is 405.
routes=$(grep -oE '"/?web/[a-z]+[^"]*"' crates/server/src/web.rs | tr -d '"' | sed 's|^/*|/|' | sort -u)
[ "$(wc -l <<< "$routes")" -ge 5 ] || fail "found no routes in web.rs"
for route in $routes; do
  [ "$route" != /web/login ] || continue
  route=$(sed "s/{[^}]*}/$root/g" <<< "$route")
  answers=$(for method in GET POST; do jar=/dev/null status -X "$method" "$url$route"; echo; done | sort -u | paste -sd' ')
  is "$route without a session" "$answers" "401 405"
done
is "a page of somebody else" "$(curl -s -o /dev/null -w '%{http_code}' -b "$jar" -H 'sec-fetch-site: cross-site' $url/web/deleted)" 403
# Safari takes no `Secure` cookie from http://localhost, and does not say where a request comes from.
safari() {
  jq -n --arg name "$account" --arg password "$password" '{name: $name, password: $password, device: "Safari"}' |
    curl -s -D - -o /dev/null -H "$1" -H "$2" -H "lagune-account: $account" -H 'content-type: application/json' \
      --data-binary @- $url/web/login | tr -d '\r'
}
answer=$(safari 'origin: http://localhost:8000' 'x: x')
is "Safari signs in" "$(grep -oE '^HTTP/1.1 [0-9]+' <<< "$answer") $(grep -i '^set-cookie' <<< "$answer" | grep -ci '; *secure' || true)" \
  "HTTP/1.1 200 0"
cookie=$(sed -nE 's/^set-cookie: ([^;]*).*/\1/Ip' <<< "$answer")
is "and stays signed in" "$(curl -s -o /dev/null -w '%{http_code}' -H "cookie: $cookie" -H "lagune-account: $account" $url/web/deleted)" 200
answer=$(safari 'origin: http://evil.example' 'host: evil.example')
is "not under another name" "$(head -1 <<< "$answer" | cut -d' ' -f2)" 403

before=$SECONDS
docker restart lagune > /dev/null
[ $((SECONDS - before)) -lt 8 ] || fail "it does not stop"
healthy lagune
is_there "the same after a restart, with the same session"

echo "--- the program"
mkdir -p "$work/home"
as_user() { env HOME="$work/home" XDG_STATE_HOME= PATH="$work/bin:$PATH" "$@"; }
[ -z "$(ldd "$work/bin/lagune" 2> /dev/null | grep '=>' || true)" ] || fail "the program needs libraries"
as_user bash -ec "$(block README.md 'lagune login')" <<< "$password"
as_user bash -ec "$(block README.md 'mkdir -p ~/Lagune')" 2> "$work/said" &
until_there() { for _ in $(seq 60); do [ -e "$1" ] && return; sleep 0.5; done; cat "$work/said"; fail "no $1"; }
until_there "$work/home/Lagune/big.bin"
cmp "$work/home/Lagune/big.bin" "$work/file" || fail "it is another file"
echo "from here" > "$work/home/Lagune/note.txt"
for _ in $(seq 60); do [ "$(names)" != "big.bin note.txt" ] || break; sleep 0.5; done
is "syncs in both directions" "$(names)" "big.bin note.txt"
as_user lagune status | head -2
pkill -x lagune
wait %1 2> /dev/null || true

echo "--- back up while a computer syncs, and restore"
cd "$work"
backup=$(block docs/self-hosting.md 'mkdir -p -m 700 lagune-backup')
keep=$(block docs/self-hosting.md 'sudo cp')
verify=$(block docs/self-hosting.md 'docker run --rm --user 0 -v "$PWD/lagune-backup":/backup:ro')
restore=$(block docs/self-hosting.md $'docker stop lagune\ndocker run --rm -v lagune:/data -v "$PWD/lagune-backup"')
whole() { is "$1" "$(bash -ec "$2" | cut -d, -f1)" "accounts: 1"; }
as_user lagune sync "$work/home/Lagune" 2> "$work/said" &
while sleep 0.05; do head -c 500000 /dev/urandom > "$work/home/Lagune/part-$((RANDOM % 40))"; done &
writes=$!
until_there "$work/home/Lagune/part-1"
for number in 1 2 3; do
  bash -ec "$backup"
  whole "backup $number, made under load, is whole" "$verify"
  [ $number != 1 ] || bash -ec "$keep"
done
kept=$(echo lagune-backup-*)
whole "the first one is still whole" "${verify//lagune-backup/$kept}"
is "and still another one" \
  "$(sudo sh -c "cmp -s lagune-backup/lagune/*/journal.sqlite $kept/lagune/*/journal.sqlite && echo the same || echo another")" another
kill $writes
is "only root can read it" "$(stat -c %a lagune-backup) $(sudo stat -c '%a %u' lagune-backup/lagune)" "700 700 0"
# Not in the backup.
echo "after the backup" > "$work/home/Lagune/newer.txt"
rm "$work/home/Lagune/note.txt"
here_and_there() {
  for _ in $(seq 120); do
    local here_now
    here_now=$(cd "$work/home/Lagune" && LC_ALL=C ls | paste -sd' ')
    [ "$(names)" != "$here_now" ] || { echo "ok: $1"; return; }
    sleep 0.5
  done
  fail "$1: $(names) instead of $here_now"
}
here_and_there "the server has what is newer"
mkdir nothing
if (cd nothing && bash -c "$restore") > /dev/null 2>&1; then fail "it restores a folder without a backup"; fi
docker start lagune > /dev/null
healthy lagune
is_there "a folder without a backup changes nothing"
docker stop lagune > /dev/null
docker run --rm -v lagune:/data alpine:3.24 sh -c 'rm -rf /data/*'
bash -ec "$restore" > /dev/null
healthy lagune
is_there "everything is back"
here_and_there "and what was newer comes back from the computer"
whole "the server is whole" "$(block docs/self-hosting.md 'docker exec lagune /lagune-server verify')"
pkill -x lagune
wait 2> /dev/null || true
sudo rm -rf lagune-backup "$kept" nothing

echo "--- a backup from before"
docker stop lagune > /dev/null
(umask 077 && docker run --rm -v lagune:/data:ro alpine:3.24 tar czf - -C /data . > good)
restore=$(block docs/self-hosting.md $'docker stop lagune\ndocker run --rm -v lagune:/data -v "$PWD":')
head -c 100000 good > lagune.tar.gz
if bash -c "$restore" > /dev/null 2>&1; then fail "it takes half a backup"; fi
docker start lagune > /dev/null
healthy lagune
is_there "half a backup changes nothing"
docker stop lagune > /dev/null
docker run --rm -v lagune:/data alpine:3.24 sh -c 'rm -rf /data/*'
mv good lagune.tar.gz
bash -ec "$restore" > /dev/null
healthy lagune
is_there "everything is back"
rm lagune.tar.gz

echo "--- moving from Nextcloud"
as() { env HOME="$work/$1" XDG_STATE_HOME= PATH="$work/bin:$PATH" "${@:2}"; }
moving="a password for moving"
docker exec -i lagune /lagune-server create /data/lagune mover <<< "$moving"
mkdir -p first/Nextcloud/{project/build,thing} second/Lagune
git init -q first/Nextcloud/project
echo "build/" > first/Nextcloud/project/.gitignore
echo "code" | tee first/Nextcloud/project/{code,build/out} > first/Nextcloud/.sync_0123456789ab.db
echo "mine" | tee first/Nextcloud/.sync_notes.txt > first/Nextcloud/thing/old
ln -s project first/Nextcloud/link
cp "$work/file" first/Nextcloud/photo.jpg
# Something else that speaks WebDAV is the server of Nextcloud. It has a file and a folder that are not here.
rclone=rclone/rclone:1.76
cp -a first/Nextcloud cloud
rm cloud/.sync_*.db
mkdir cloud/deselected
echo "a film" | tee cloud/deselected/film.mp4 > cloud/film.mp4
printf ' ' > first/Nextcloud/film.mp4.nextcloud
others+=(lagune-cloud)
docker run -d --name lagune-cloud -v "$work/cloud":/data:ro -p 127.0.0.1:8002:8080 $rclone serve webdav /data \
  --addr :8080 --baseurl /remote.php/dav/files/you --user you --pass app-password > /dev/null
cat > bin/rclone <<SH
#!/bin/sh
exec docker run --rm --network host --user $(id -u):$(id -g) -e XDG_CONFIG_HOME="\$HOME/.config" -v "$work":"$work" $rclone "\$@"
SH
chmod +x bin/rclone
said=$(as first bash -ec "$(block docs/moving.md 'lagune check')")
is "check names what stays" "$(grep -cE '^  "(project/\.git|project/build|link)": ' <<< "$said")" 3
is "and what is not here" "$(grep -c '^  "film\.mp4\.nextcloud"$' <<< "$said")" 1
is "and that Nextcloud is there" "$(grep -c '^  Nextcloud .*\.sync_0123456789ab\.db"$' <<< "$said")" 1
ask_cloud=$(block docs/moving.md 'rclone config' | sed 's|https://cloud.example.com|http://127.0.0.1:8002|')
for _ in $(seq 60); do [ "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8002/)" = 000 ] || break; sleep 0.5; done
if as first bash -ec "$ask_cloud" > said-cloud 2>&1; then cat said-cloud; fail "rclone does not miss anything"; fi
is "the server of Nextcloud has more" "$(grep -oE '(deselected/)?film\.mp4: file not in' said-cloud | sort | paste -sd';')" \
  "deselected/film.mp4: file not in;film.mp4: file not in"
rm first/Nextcloud/film.mp4.nextcloud
cp -a cloud/{deselected,film.mp4} first/Nextcloud
has_all() { as first bash -ec "$2" > said-cloud 2>&1 || { cat said-cloud; fail "$1"; }; echo "ok: $1"; }
has_all "not when everything is loaded" "$ask_cloud"
copy=$(block docs/moving.md 'lagune pause')
compare=$(block docs/moving.md 'diff -r')
for one in first second; do as $one lagune login http://localhost:8000 mover $one <<< "$moving"; done
as first bash -ec "$copy"
has_all "nor is anything missing in the copy" "$(sed -n '/^rclone check/s/Nextcloud /Lagune /p' <<< "$ask_cloud")"
for one in first second; do as $one lagune sync "$work/$one/Lagune" 2>> "$work/said" & done
different() { as second bash -c "$compare" | sed "s|$work/second/||g" | LC_ALL=C sort | paste -sd';'; }
moved() {
  # As if Nextcloud had brought them there.
  rm -rf second/Nextcloud
  cp -a first/Nextcloud second
  local expected="$2Only in Nextcloud/project: .git;Only in Nextcloud/project: build;Only in Nextcloud: link"
  for _ in $(seq 120); do [ "$(different || true)" != "$expected" ] || break; sleep 0.5; done
  is "$1" "$(different || true)" "$expected"
}
moved "the second computer only lacks what check has named" ""
echo "later" > first/Nextcloud/later.txt
rm first/Nextcloud/photo.jpg
as first bash -ec "$copy"
moved "also after copying again, and nothing was deleted" "Only in Lagune: photo.jpg;"
pkill -x lagune
wait 2> /dev/null || true
echo "newer" > first/Lagune/project/code
as first bash -ec "$copy"
is "a copy leaves alone what is newer" "$(cat first/Lagune/project/code)" newer
# Not sent yet, so there is no other one.
rm -r first/Lagune/{thing,link}
echo "only here" | tee first/Lagune/thing > first/Lagune/link
as first bash -ec "$copy"
is "nor does it lose a file that is a folder or a link in Nextcloud" "$(cat first/Lagune-replaced/*/{thing,link} | paste -sd' ')" \
  "only here only here"
rm -r first/Nextcloud/deselected
echo "a file now" > first/Nextcloud/deselected
said=$(as first bash -c "$copy" 2>&1)
is "a folder that became a file is named" "$(grep -c 'could not make way for new regular file: deselected$' <<< "$said")" 1
is "and the sync goes on" "$(as first lagune status | grep -c paused || true)" 0
said=$(as first bash -c "$compare" | grep -c '^File .*/Nextcloud/deselected is a regular file while file .*/Lagune/deselected is a directory$' || true)
is "also by the comparison" "$said" 1
mv first/Lagune/deselected first/Lagune/deselected-old
as first bash -ec "$copy"
is "with another name for the folder it arrives" "$(cat first/Lagune/deselected{,-old/film.mp4} | paste -sd' ')" "a file now a film"
as first bash -ec "$(block docs/moving.md 'mv -T ~/Nextcloud ')"
rm -r first/Lagune/{thing,later.txt}
mkdir first/Lagune/later.txt
echo "in Lagune" | tee first/Lagune/{new.txt,later.txt/inside} > first/Lagune/thing
now() { (cd first/Lagune && find . -type f -exec sha256sum {} + | sort | sha256sum); }
before=$(now)
as first bash -c "$copy" 2> /dev/null
is "after the switch, a copy changes nothing" "$(now)" "$before"
mkdir first/Nextcloud
as first bash -c "$copy"
is "nor if there is an empty folder" "$(now)" "$before"
back=$(block docs/moving.md 'mv -T ~/Nextcloud-old')
if as first bash -ec "$back" 2> /dev/null; then fail "rsync does not say that a folder is in the way"; fi
mv first/Nextcloud/thing first/Nextcloud/thing-old
as first bash -ec "$(tail -n 1 <<< "$back")"
is "and back" "$(cat first/Nextcloud/{new.txt,later.txt/inside,thing,project/code} | paste -sd' ') $([ -e first/Nextcloud/.cloud-unfinished ] || echo clean)" \
  "in Lagune in Lagune in Lagune newer clean"
is "and what was replaced there is still there" "$(cat first/Nextcloud-replaced/*/{later.txt,project/code} | paste -sd' ')" "later code"
docker rm -f lagune-cloud > /dev/null

echo "--- new password"
cd "$here"
bash -ec "$(block docs/self-hosting.md 'docker exec -i lagune')" <<< "a new password, long enough"
is "browsers are signed out" "$(status $url/web/deleted)" 401
is "the old password" "$(sign_in "$password")" 401
is "the new one" "$(sign_in "a new password, long enough")" 200
as_user lagune versions big.bin > /dev/null || fail "the computer that syncs is signed out"
password="a new password, long enough"
bash -ec "$(block docs/self-hosting.md 'docker exec -i lagune') all" <<< "$password"
if as_user lagune versions big.bin > /dev/null 2>&1; then fail "the computer that syncs is not signed out"; fi
echo "ok: with all, the computer that syncs is signed out"
is "signs in again" "$(sign_in "$password")" 200
grep -q "^signed in: \"$account\" .*\"Test\"" <<< "$(docker logs lagune 2>&1)" || fail "the log does not say who signs in"

{ docker logs lagune; docker top lagune; docker history --no-trunc $image; } > "$work/seen" 2>&1
! grep -qE "your-password|$password" "$work/seen" || fail "a password can be read"
echo "ok: no password is in a log, the process list or a layer"

echo "--- what docs/self-hosting.md says about variables and days"
days=$(grep -oE 'start /data 0\.0\.0\.0:8000 [0-9]+' docs/self-hosting.md)
others+=(lagune-days)
# shellcheck disable=SC2086
docker run -d --name lagune-days -p 127.0.0.1:8001:8000 -e LAGUNE_ACCOUNT="$account" -e LAGUNE_PASSWORD="$password" \
  -e LAGUNE_KEEP_FREE_MB=1000000000 -e LAGUNE_ADDRESS_HEADER=cf-connecting-ip $image $days > /dev/null
healthy lagune-days
echo "ok: starts with $days"
(
  url=http://localhost:8001 jar=$work/days
  is "signs in" "$(sign_in "$password" -H 'cf-connecting-ip: 198.51.100.1')" 200
  upload / "$work/file" big.bin
  is "LAGUNE_KEEP_FREE_MB" "$code" 507
  for _ in $(seq 10); do code=$(sign_in wrong -H 'cf-connecting-ip: 198.51.100.2'); done
  is "ten tries for the address in LAGUNE_ADDRESS_HEADER" "$code" 401
  is "not eleven" "$(sign_in wrong -H 'cf-connecting-ip: 198.51.100.2')" 429
  is "another address" "$(sign_in wrong -H 'cf-connecting-ip: 198.51.100.3')" 401
)
docker rm -fv lagune-days > /dev/null

echo "--- site"
code=0
docker stop lagune > /dev/null
answer=$(docker run --rm -v lagune:/data $image site /data 0.0.0.0:8000 2>&1) || code=$?
is "refuses a volume with an account" "$code $([ -n "$answer" ] && echo "and says why")" "1 and says why"
docker start lagune > /dev/null
healthy lagune
is_there "the account is as it was"
docker run -d --name lagune-site --read-only --tmpfs /tmp --cap-drop ALL --security-opt no-new-privileges \
  --memory 512m -v lagune-site:/data -p 127.0.0.1:8001:8000 $image site /data 0.0.0.0:8000 > /dev/null
healthy lagune-site
echo "ok: healthy with a read-only file system and no capabilities"
url=http://localhost:8001
for path in / /en /datenschutz /robots.txt /sitemap.xml /favicon.ico /demo/; do is "$path" "$(curl -s -o /dev/null -w '%{http_code}' $url$path)" 200; done
! curl -s $url/robots.txt | grep -q '^Disallow: /' || fail "robots.txt hides that the demo is not to be listed"
curl -s -D - -o /dev/null $url/demo/ | grep -qi '^x-robots-tag:.*noindex' || fail "the demo can be indexed"
state() { ask -c "$jar" "$url/demo/" | grep -oP 'id="start">\K[^<]*'; }
visit() { jar=$work/$1; account=$(state | jq -r .account); }
demo_names() { ask "$url/demo/web/folder/$root" | jq -r '[.entries[].name] | sort | join(" ")'; }
visit one
samples=$(state | jq -r '[.root.entries[].name] | sort | join(" ")')
[ -n "$samples" ] || fail "the demo is empty"
echo "ok: the demo has files without signing in: $samples"
echo "mine" > "$work/small"
upload /demo/ "$work/small" mine.txt
is "a visitor uploads" "$code" 200
mine=$id
grep -qw mine.txt <<< "$(demo_names)" || fail "the visitor does not see it"
visit two
is "another one does not see it" "$(state | jq -r '[.root.entries[].name] | sort | join(" ")')" "$samples"
[ "$(status "$url/demo/web/file/$mine")" != 200 ] || fail "another visitor can read it"
upload /demo/ "$work/small" theirs.txt
is "but has files of their own" "$code" 200
! grep -qw mine.txt <<< "$(demo_names)" || fail "another visitor sees the file"
! grep -qw theirs.txt <<< "$(jar=$work/one demo_names)" || fail "the first visitor sees the other file"
cat "$work/file" "$work/small" "$work/small" > "$work/more"
head -c 2000000 /dev/zero >> "$work/more"
upload /demo/ "$work/more" more.bin
is "more than 20 MB" "$code" 507
for path in login sync put get chunks versions deleted restore devices revoke signed-in sign-out web/login web/upload \
  web/folder/$root app demo/web/login demo/web/logout demo/web/browsers demo/web/devices demo/web/devices/out \
  demo/web/password; do
  for method in GET POST; do
    code=$(status -X $method -H 'content-type: application/json' --data-binary '{}' "$url/$path")
    [ "$code" = 404 ] || fail "$method /$path is $code"
  done
done
echo "ok: no accounts, devices or sessions there"
echo "memory: $(docker stats --no-stream --format '{{.Name}} {{.MemUsage}}' lagune lagune-site | paste -sd' ')"
docker restart lagune-site > /dev/null
healthy lagune-site
! grep -qw mine.txt <<< "$(jar=$work/one demo_names 2> /dev/null || true)" || fail "a copy is there after a restart"
echo "ok: no copy survives a restart"
docker rm -f lagune-site > /dev/null

echo "--- compose, behind each proxy"
clean
for bad in "" "eleven sign"; do
  code=0
  answer=$(docker run --rm -e LAGUNE_ACCOUNT=you -e LAGUNE_PASSWORD="$bad" $image 2>&1) || code=$?
  is "refuses the password '$bad'" "$code $(grep -c 'LAGUNE_PASSWORD.*12' <<< "$answer")" "1 1"
done
mkdir "$work/compose"
cp compose.yaml "$work/compose"
block docs/self-hosting.md LAGUNE_ACCOUNT > "$work/compose/.env"
cd "$work/compose"
addresses=$(docker compose config --format json | jq -r '.services[].ports[]?.host_ip')
is "reached only from this computer" "$addresses" 127.0.0.1
bash -ec "$(block docs/self-hosting.md 'chmod 600 .env')" > /dev/null 2>&1 || fail "docker compose up"
healthy lagune
account=$(variable LAGUNE_ACCOUNT) password=$(variable LAGUNE_PASSWORD)
is "only its owner can read .env" "$(stat -c %a .env)" 600
sed -i '/^LAGUNE_PASSWORD=/d' .env
docker compose up -d > /dev/null 2>&1 || fail "docker compose up without a password"
cd "$here"
healthy lagune
is "the account needs no password in the container" "$(variable LAGUNE_PASSWORD)" ""

name=files.example.com
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=$name" -keyout "$work/$name.key" -out "$work/$name.pem" 2> /dev/null
# The proxies of the documents listen on every address. Here they are told to take only the two that are asked below,
# because some computers of GitHub have something of their own on port 443 of another one. The rest is as documented.
bridge=$(docker network inspect -f '{{(index .IPAM.Config 0).Gateway}}' bridge)
# listen <what the line is in the document> <what it is here>
listen() {
  local block
  block=$(cat)
  [ "$(grep -cxF -- "$1" <<< "$block")" = 1 ] || fail "docs/self-hosting.md does not have one line '$1'"
  echo "${block/"$1"/"$2"}"
}
block docs/self-hosting.md 'server {' |
  listen "    listen 443 ssl;" "    listen 127.0.0.1:443 ssl; listen $bridge:443 ssl;" > "$work/nginx.conf"
{
  printf '{\n\tlocal_certs\n}\n'
  block docs/self-hosting.md "$name {" | listen "$name {" "$name {"$'\n\t'"bind 127.0.0.1 $bridge"
} > "$work/Caddyfile"
timeout=$(block docs/self-hosting.md --entrypoints.https)
cat > "$work/traefik.yaml" <<YAML
http:
  routers:
    lagune: { rule: "Host(\`$name\`)", entryPoints: [https, bridge], service: lagune, tls: {}, middlewares: [gzip] }
  middlewares:
    gzip: { compress: {} }
  services:
    lagune: { loadBalancer: { servers: [{ url: "http://127.0.0.1:8000" }] } }
YAML
# On a computer that has nothing but its certificates, among them the one that Caddy has made for itself.
program_in_alpine() {
  docker cp proxy-caddy:/data/caddy/pki/authorities/local/root.crt "$work/root.crt" > /dev/null
  local run=(docker run --rm -i --network host --add-host "$name:127.0.0.1" -v "$work/bin/lagune:/usr/local/bin/lagune:ro")
  local login="lagune login https://$name $account alpine"
  if "${run[@]}" alpine:3.24 $login <<< "$password" > /dev/null 2>&1; then fail "it trusts any certificate"; fi
  # In a volume, because the files of a container itself have no number that stays, and `lagune` refuses such a disk.
  "${run[@]}" -v /synced -v "$work/root.crt:/etc/ssl/certs/ca-certificates.crt:ro" -v "$work/file:/file:ro" \
    alpine:3.24 sh -ec "
    $login
    timeout 60 lagune sync /synced &
    for _ in \$(seq 50); do ! cmp -s /file /synced/caddy.bin || exit 0; sleep 1; done
    exit 1" <<< "$password" > "$work/said" 2>&1 || { cat "$work/said"; fail "the program does not sync through TLS"; }
  echo "ok: the program signs in and syncs through TLS in an empty Alpine, and refuses a wrong certificate"
}
proxy() {
  # Also by something that listens on every address.
  taken() { ss -Hltn 'sport = :443' | grep -F -e " 127.0.0.1:443 " -e " $bridge:443 " -e " 0.0.0.0:443 " -e " *:443 " -e " [::]:443 "; }
  for _ in $(seq 60); do taken > /dev/null || break; sleep 1; done
  ! taken || { sudo -n ss -ltnp 'sport = :443' || true; fail "$1: the port 443 is taken"; }
  docker run -d --name "proxy-$1" --network host "${@:2}" > /dev/null
  others+=("proxy-$1")
}
through() {
  # A server that starts anew has forgotten the tries.
  docker restart lagune > /dev/null
  healthy lagune
  url=https://$name jar=$work/$1 to=(--resolve "$name:443:127.0.0.1")
  for _ in $(seq 60); do [ "$(status $url/health)" != 200 ] || break; sleep 0.5; done
  is "$1: signs in" "$(sign_in "$password")" 200
  upload / "$work/file" "$1.bin"
  is "$1: uploads 20 MB" "$code" 200
  file=$id
  is_there "$1: downloads it"
  ask -D - -o /dev/null $url/ | grep -qi '^strict-transport-security' || fail "$1: the server does not know of TLS"
  if [ "$1" = caddy ]; then
    program_in_alpine
    # That one has signed in too, so the tries are counted anew, with one that succeeds as above.
    docker restart lagune > /dev/null
    healthy lagune
    is "$1: signs in again" "$(sign_in "$password")" 200
  fi
  # The visitor claims another address each time.
  tries=1
  while code=$(sign_in "wrong $tries" -H "x-forwarded-for: 198.51.100.$tries"); [ "$code" = 401 ]; do
    tries=$((tries + 1))
    [ $tries -lt 30 ] || break
  done
  is "$1: tries to sign in" "$tries, then $code" "10, then 429"
  to=(--resolve "$name:443:$bridge")
  is "$1: somebody else meanwhile" "$(sign_in "$password")" 200
  docker rm -f "proxy-$1" > /dev/null
}
proxy nginx -v "$work/nginx.conf:/etc/nginx/conf.d/default.conf:ro" -v "$work/$name.pem:/etc/ssl/$name.pem:ro" \
  -v "$work/$name.key:/etc/ssl/$name.key:ro" nginx:1.29-alpine
through nginx
proxy caddy -v "$work/Caddyfile:/etc/caddy/Caddyfile:ro" caddy:2-alpine
through caddy
proxy traefik -v "$work/traefik.yaml:/lagune.yaml:ro" traefik:v3.8 --providers.file.filename=/lagune.yaml \
  --entrypoints.https.address=127.0.0.1:443 "$timeout" \
  "--entrypoints.bridge.address=$bridge:443" "${timeout/.https./.bridge.}"
through traefik
echo "memory: $(docker stats --no-stream --format '{{.MemUsage}}' lagune)"
echo "green after $SECONDS s"
