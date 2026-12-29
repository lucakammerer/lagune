"""What `lagune` does if an answer comes late or never. usage: hang.py <lagune> <lagune-server> <part>"""
import hashlib, hmac, json, os, re, shutil, signal, socket, subprocess, sys, tempfile, threading, time
lagune, server, part = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), sys.argv[3]
here = os.path.dirname(os.path.abspath(__file__))
base = os.path.realpath(tempfile.mkdtemp()); is_mac = sys.platform == "darwin"
P = "correct horse battery"
began = time.time()
def result(*a): print("RESULT", *a, flush=True)
def note(*a): print(f"[{time.time() - began:.0f}]", *a, flush=True)
def env(home): return {**os.environ, "XDG_STATE_HOME": f"{base}/{home}"}
def run(home, *args, input=P + "\n"):
    start = time.time()
    r = subprocess.run([lagune, *args], input=input, capture_output=True, text=True, env=env(home), timeout=600)
    return r.returncode, r.stdout.strip(), r.stderr.strip(), round(time.time() - start, 1)
def status(home):
    r = subprocess.run([lagune, "status", "--json"], capture_output=True, env=env(home))
    return json.loads(r.stdout)
def files(home): return sorted(os.listdir(f"{base}/{home}/lagune")) if os.path.exists(f"{base}/{home}/lagune") else []
def wait(what, seconds=60):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if what(): return True
        except Exception: pass
        time.sleep(.3)
    return False
class Server:
    def __init__(self, name, port):
        self.folder, self.port = f"{base}/{name}", port; os.makedirs(self.folder)
        subprocess.run([server, "create", self.folder, "ada"], input=P + "\n", text=True, check=True, capture_output=True)
        self.process = subprocess.Popen([server, "serve", self.folder, f"127.0.0.1:{port}"], stderr=subprocess.DEVNULL)
        assert wait(lambda: subprocess.run([server, "health", f"127.0.0.1:{port}"], capture_output=True).returncode == 0)
        self.url = f"http://127.0.0.1:{port}"
        assert run(name + "-watcher", "login", self.url, "ada", "watcher")[0] == 0; self.name = name
    def devices(self): return re.findall(r'^\S+: "(.*?)"', run(self.name + "-watcher", "devices")[1], re.M)
    def factor(self):
        import sqlite3
        d = sqlite3.connect(self.folder + "/accounts.sqlite"); d.execute("INSERT INTO second_factors SELECT id, zeroblob(20), 0 FROM accounts"); d.commit(); d.close()
class Line:
    def __init__(self, port, target):
        self.file, self.url = f"{base}/line-{port}", f"http://127.0.0.1:{port}"; self.set("pass")
        subprocess.Popen([sys.executable, here + "/proxy.py", str(port), str(target), self.file]); time.sleep(1)
    def set(self, mode): open(self.file + ".new", "w").write(mode); os.replace(self.file + ".new", self.file)
def code():
    d = hmac.digest(bytes(20), (int(time.time()) // 30).to_bytes(8, "big"), "sha1"); s = d[-1] & 15
    return f"{(int.from_bytes(d[s:s + 4], 'big') & 0x7fffffff) % 10**6:06}"
def fresh_code(): time.sleep(31 - time.time() % 30); return code()
def sync(home, folder): os.makedirs(folder, exist_ok=True); return subprocess.Popen([lagune, "sync", folder], stderr=subprocess.DEVNULL, env=env(home))
def watch(name, home, seconds, until=None):
    """How long `silent` was at most, and when it was first above 60."""
    start, most, first, last = time.time(), 0, None, None
    while time.time() - start < seconds:
        s = status(home); silent = s["silent"]
        if silent is None: silent = 0
        most = max(most, silent)
        if silent > 60 and first is None: first = round(time.time() - start)
        if (s["state"], s["changes_left"]) != last: last = (s["state"], s["changes_left"]); note(name, last, "silent", silent) if most < 3 or silent > 20 else None
        if until and until(s): break
        time.sleep(1)
    result(f"{name}: {round(time.time() - start)} s, silent at most {most} s, first above 60 after {first} s, in the end {s['state']} {s['changes_left']} {(s['reason'] or {}).get('code')}")

def logins():
    s = Server("s", 4860); l = Line(4861, 4860)
    s.process.send_signal(signal.SIGSTOP)
    r = run("a", "login", s.url, "ada", "stopped", "--json"); result("A1 login, server stands still:", r[0], r[1], r[3], "s, files", files("a"))
    s.process.send_signal(signal.SIGCONT); time.sleep(5); result("A1 it goes on, devices:", s.devices())
    l.set("hold"); r = run("b", "login", l.url, "ada", "held", "--json"); result("A2 login, answer never comes:", r[0], r[1], r[3], "s, files", files("b"), "devices:", s.devices())
    l.set("pass"); r = run("b", "login", l.url, "ada", "held", "--json"); result("A2 again:", r[0], r[1], "devices:", s.devices())
    for seconds in (25, 35):
        l.set(f"delay {seconds}"); r = run(f"c{seconds}", "login", l.url, "ada", f"after {seconds}", "--json"); result(f"A3 answer after {seconds} s:", r[0], r[1], r[3], "s, devices:", s.devices())
    l.set("pass"); run("d", "login", l.url, "ada", "late sign-out"); p = sync("d", base + "/D"); wait(lambda: status("d")["state"] == "synced")
    s.process.send_signal(signal.SIGSTOP); r = run("d", "sign-out", "--json"); result("A4 sign-out, server stands still:", r[0], r[1], r[3], "s, state", status("d")["state"])
    s.process.send_signal(signal.SIGCONT); time.sleep(15); result("A4 it goes on: sync ended with", p.poll(), "devices:", s.devices(), "sign-out again:", run("d", "sign-out", "--json")[:2], status("d")["state"])
    p.poll() is None and p.kill()
    s.factor(); c = fresh_code()
    l.set("delay 20"); r = run("e", "login", l.url, "ada", "factor slow", "--json", input=f"{P}\n{c}\n"); result("A5 second factor, each answer after 20 s:", r[0], r[1], r[3], "s")
    l.set("pass"); c = fresh_code()
    # Only the second question is held.
    l.set("delay 16")
    def later(): time.sleep(17.5); l.set("hold")
    threading.Thread(target=later).start()
    r = run("f", "login", l.url, "ada", "factor held", "--json", input=f"{P}\n{c}\n"); result("A6 second factor, no answer to the code:", r[0], r[1], r[3], "s, devices:", s.devices())
    l.set("pass"); r = run("f", "login", l.url, "ada", "factor held", "--json", input=f"{P}\n{c}\n"); result("A6 the same code again:", r[0], r[1])

def pulse():
    s = Server("s", 4860); jobs = []
    def job(f):
        def safe():
            try: f()
            except Exception as e: result(f.__name__, "FAILED", repr(e))
        t = threading.Thread(target=safe); t.start(); jobs.append(t); time.sleep(4)
    def computer(n):
        l = Line(4870 + n, 4860); h = f"p{n}"; r = run(h, "login", l.url, "ada", h); assert r[0] == 0, r
        p = sync(h, f"{base}/F{n}"); assert wait(lambda: status(h)["state"] == "synced"); return l, h, p
    def dead(): l, h, p = computer(1); l.set("hold"); watch("B1 nothing answers, not even /health", h, 330); l.set("pass"); watch("B1 and answers again", h, 40)
    def busy(): l, h, p = computer(2); l.set("hold-but-health"); watch("B2 no answer, /health is ok", h, 330)
    def ill(): l, h, p = computer(3); l.set("hold-503"); watch("B3 no answer, /health says 503", h, 330)
    def paused(): l, h, p = computer(4); run(h, "pause"); watch("B4 paused", h, 240)
    def line(n, rate):
        def slow():
            l, h, p = computer(n); l.set(f"rate {rate}"); open(f"{base}/F{n}/film", "wb").write(os.urandom(12_000_000)); watch(f"B5 a line with {rate} bytes a second", h, 420)
        return slow
    def full():
        disk = base + "/small"; os.makedirs(disk)
        if is_mac:
            subprocess.run(["hdiutil", "create", "-size", "60m", "-fs", "APFS", "-volname", "small", base + "/small.dmg"], check=True, capture_output=True)
            subprocess.run(["hdiutil", "attach", "-nobrowse", "-mountpoint", disk, base + "/small.dmg"], check=True, capture_output=True)
        else:
            subprocess.run(f"truncate -s 60M {base}/small.img && mkfs.ext4 -q {base}/small.img && sudo mount -o loop {base}/small.img {disk} && sudo chown $USER {disk}", shell=True, check=True)
        r = run("small", "login", s.url, "ada", "small"); p = sync("small", base + "/F9"); assert wait(lambda: status("small")["state"] == "synced"), r
        try:
            with open(disk + "/fill", "wb", 0) as f:
                while True: f.write(bytes(4096))
        except OSError as e: note("full:", e)
        open(base + "/F9/new", "w").write("1")
        watch("B6 the disk with the state is full", "small", 150)
        result("B6 status:", json.dumps(status("small"))[:300])
    for j in (dead, busy, ill, paused, line(5, 30000), line(6, 4000), full): job(j)
    for t in jobs: t.join()

def large():
    s = Server("s", 4860); folder = base + "/L"
    for n in range(200_000):
        if n % 1000 == 0: os.makedirs(f"{folder}/{n // 1000}")
        open(f"{folder}/{n // 1000}/{n}", "w").write(str(n))
    subprocess.run(f"openssl enc -aes-128-ctr -K {'0' * 32} -iv {'0' * 32} < /dev/zero 2>/dev/null | head -c 5000000000 > {folder}/film", shell=True)
    note("made"); run("l", "login", s.url, "ada", "l"); p = sync("l", folder)
    watch("B7 200,000 files and one of 5 GB", "l", 2400, lambda x: x["state"] == "synced"); p.kill(); p.wait()
    p = sync("l", folder); watch("B7 after a restart", "l", 900, lambda x: x["state"] == "synced")

def clock():
    s = Server("s", 4860); run("k", "login", s.url, "ada", "k"); p = sync("k", base + "/K"); wait(lambda: status("k")["state"] == "synced")
    def shift(seconds): subprocess.run(["sudo", "date", "-s", f"@{int(time.time()) + seconds}"], check=True, capture_output=True)
    subprocess.run("sudo systemctl stop chrony systemd-timesyncd", shell=True, capture_output=True)
    for by in (3600, -3600, -3600):
        shift(by); above = 0
        for _ in range(100):
            silent = status("k")["silent"]; above += (silent or 0) > 60; time.sleep(.2)
        result(f"B8 clock changed by {by} s: silent was above 60 for {above / 5:.0f} of 20 s")
    p.send_signal(signal.SIGSTOP); shift(-3600); time.sleep(80); result("B8 stopped, then the clock went back: silent after 80 s:", status("k")["silent"]); p.send_signal(signal.SIGCONT); shift(7200)

def fake(answer, port, close=True):
    door = socket.socket(); door.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); door.bind(("127.0.0.1", port)); door.listen(8)
    def serve():
        while True:
            c = door.accept()[0]
            try: c.recv(65536); c.sendall(answer)
            except OSError: pass
            c.close()
    threading.Thread(target=serve, daemon=True).start()
def codes():
    s = Server("s", 4860); show = lambda r: (r[1] or r[2])[:260]
    result("C1 https to a server without TLS:", show(run("x", "login", "https://127.0.0.1:4860", "ada", "x", "--json")))
    html = b"<html>hi</html>"
    answers = {"nothing": b"", "half a head": b"HTTP/1.1 200 OK\r\nContent-Le", "half a body": b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\nabc", "ssh": b"SSH-2.0-OpenSSH_9.6\r\n",
      "cut chunks": b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n20\r\nabc"}
    for status_line in ("301 Moved Permanently", "401 Unauthorized", "403 Forbidden", "404 Not Found", "408 Request Timeout", "413 Content Too Large", "421 Misdirected Request", "425 Too Early", "500 Error", "502 Bad Gateway", "504 Gateway Timeout"):
        answers[status_line] = f"HTTP/1.1 {status_line}\r\nContent-Length: {len(html)}\r\nConnection: close\r\n\r\n".encode() + html
    for n, (name, answer) in enumerate(answers.items()):
        fake(answer, 4900 + n); r = run("x", "login", f"http://127.0.0.1:{4900 + n}", "ada", "x", "--json"); result(f"C2 {name}:", show(r))
    # What the device knows is damaged
    def broken(name, change):
        h = "y" + name.replace(" ", ""); run(h, "login", s.url, "ada", h); p = sync(h, f"{base}/Y{h}"); open(f"{base}/Y{h}/a", "w").write("1")
        for n in range(300): open(f"{base}/Y{h}/{n}", "w").write(str(n))
        wait(lambda: status(h)["state"] == "synced"); p.terminate(); p.wait()
        state = f"{base}/{h}/lagune"; data = [f for f in os.listdir(state) if f.endswith(".sqlite")][0]
        change(f"{state}/{data}")
        q = subprocess.Popen([lagune, "sync", f"{base}/Y{h}", "--json"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, env=env(h)); time.sleep(8)
        if q.poll() is None: x = status(h); q.kill(); result(f"C3 {name}: goes on, {x['state']} {x['reason']}")
        else: result(f"C3 {name}: ends,", q.stdout.read().strip()[:300])
        result(f"C3 {name}: sign-out:", run(h, "sign-out", "--json")[:2])
    def write(at, count):
        def f(path):
            for more in ("-wal", "-shm"): os.path.exists(path + more) and os.remove(path + more)
            size = os.path.getsize(path)
            with open(path, "r+b") as file: file.seek(at if at < size else size // 2); file.write(os.urandom(count))
        return f
    broken("head", write(0, 100)); broken("a page", write(8192, 4096)); broken("empty", lambda p: open(p, "w").close()); broken("cut", lambda p: os.truncate(p, os.path.getsize(p) // 2 + 100))
    def gone(p):
        for more in ("", "-wal", "-shm"): os.path.exists(p + more) and os.remove(p + more)
    broken("gone", gone)
    for name, change in {"number": lambda t: re.sub(r"\n-?\d+\n", "\nx\n", t), "cut short": lambda t: t[:20], "not text": None}.items():
        h = "z" + name.replace(" ", ""); run(h, "login", s.url, "ada", h); path = f"{base}/{h}/lagune/login"; text = open(path).read()
        open(path, "wb").write(b"\xff\xfe\n1\n2\n" if change is None else change(text).encode())
        token = text.splitlines()[2]
        r = run(h, "status", "--json"); r2 = run(h, "sign-out", "--json")
        kept = subprocess.run(["security", "find-generic-password", "-s", "Lagune", "-a", token.split()[1]], capture_output=True).returncode == 0 if is_mac else None
        result(f"C4 login damaged, {name}: status {r[1][:80]} | sign-out {r2[:3]} | token still in the keychain: {kept} | still listed: {h in s.devices()}")
{"logins": logins, "pulse": pulse, "large": large, "clock": clock, "codes": codes}[part]()
subprocess.run("pkill -9 -x lagune; pkill -9 -x lagune-server", shell=True); os._exit(0)
