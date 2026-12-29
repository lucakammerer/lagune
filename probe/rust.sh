# Changes the program in one place each, and looks whether a test notices.
set -u
cd "$(dirname "$0")/.."
export CARGO_INCREMENTAL=1 CARGO_PROFILE_DEV_DEBUG=0
try() { # name, file, old, new
  python3 - "$2" "$3" "$4" <<'PY' || { echo "RESULT $1: does not apply"; return; }
import sys
path, old, new = sys.argv[1:]; text = open(path).read(); assert text.count(old) == 1, text.count(old)
open(path, "w").write(text.replace(old, new))
PY
  [ -z "${CHECK:-}" ] || { git checkout -q crates; return; }
  # shellcheck disable=SC2086
  if cargo test --locked --no-fail-fast ${WHAT:--p client} -- ${ONLY:-} > log.txt 2>&1; then echo "RESULT $1: GREEN, nobody notices"; else
    grep -q "^error" log.txt && ! grep -q "^test " log.txt && tail -30 log.txt
    echo "RESULT $1: red, $(grep -E '^test .*FAILED' log.txt | tr '\n' ' ')"; fi
  git checkout -q crates
}
c=crates/client/src
if [ "$PART" = mac ]; then
  export ONLY=the_token_is_in_the_keychain WHAT="-p client --test cli"
  try "a device stays signed in if the keychain takes nothing" $c/main.rs 'let _ = Remote::new(url, &token).impatient().revoke(number);' ''
  try "sign-out leaves the token in the keychain" $c/token.rs "keychain::delete(name);" "let _ = name;"
fi
if [ "$PART" = 1 ]; then
  try nothing $c/main.rs "/// Whole or not at all, also if the process is killed." "/// Whole or not at all, also if the process is killed!"
  try "what an earlier process wrote counts as current" $c/status.rs "let is_current = known.as_ref().map(|known| known.process) == process;" "let is_current = true;"
  try "running is always true" $c/status.rs "running: process.is_some()," "running: true,"
  try "the kind of a failure is gone" $c/status.rs 'why.code = "some".into();' ''
  try "a list without an end" $c/status.rs ".take(RECENT)" ".take(usize::MAX)"
fi
if [ "$PART" = 2 ]; then
  try "too many tries is no answer" $c/lib.rs '429 => ErrorKind::QuotaExceeded,' '429 => ErrorKind::InvalidData,'
  try "until-closed does nothing" $c/main.rs "    process::exit(0)" "    loop { thread::park() }"
  try "changes from before are forgotten" $c/status.rs ".chain(&self.before)" ".chain(&Vec::new())"
  try "the number of the last process stays" $c/main.rs "let _ = status::begin(&state, login.number);" ""
  try "a sign only at the start" $c/pulse.rs "        if quiet < PATIENCE || WAITING.load(Relaxed) > 0 && is_there() {
            tell();
        }" "        let _ = (&tell, &is_there);"
fi
if [ "$PART" = 3 ]; then
  try "a sign for ever, also without an answer" $c/pulse.rs "if quiet < PATIENCE || WAITING.load(Relaxed) > 0 && is_there() {" "if quiet < u32::MAX || is_there() {"
  try "a server that works for long is not asked" $c/pulse.rs "WAITING.load(Relaxed) > 0 && is_there()" "WAITING.load(Relaxed) > u32::MAX - 1 && is_there()"
  try "a login waits for ever" $c/lib.rs '    let question = (name, password, device);
    ask(&agent(Some(PATIENCE))' '    let question = (name, password, device);
    ask(&agent(None)'
  try "a sign-out waits for ever" $c/main.rs ".and_then(|server| server.impatient().revoke(login.number))" ".and_then(|server| server.revoke(login.number))"
  try "a wrong certificate has no name" $c/lib.rs '_ if has_wrong_certificate(error) => "wrong_certificate",' ''
  try "nobody can sign out with a damaged login" $c/main.rs "Err(error) if error.kind() == ErrorKind::InvalidData => {" "Err(error) if error.kind() == ErrorKind::InvalidData && false => {"
fi
