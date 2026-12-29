import json, os, pathlib, random, re, socket, subprocess, sys, threading, time
lagune, server = map(os.path.abspath, sys.argv[1:3])
w = pathlib.Path(sys.argv[3]); w.mkdir()
password = "correct horse battery"
(w/"server").mkdir()
subprocess.run([server, "create", w/"server", "ada"], input=password+"\n", text=True, check=True)
subprocess.Popen([server, "serve", w/"server", "127.0.0.1:4850"], stdout=open(w/"server.log","w"), stderr=subprocess.STDOUT)
time.sleep(2)
rate = [0]
def carry(a, b):
    try:
        while d := a.recv(65536):
            if rate[0]: time.sleep(len(d)/rate[0])
            b.sendall(d)
    except OSError: pass
    try: b.shutdown(socket.SHUT_WR)
    except OSError: pass
def proxy():
    l = socket.create_server(("127.0.0.1", 4860))
    while True:
        a, _ = l.accept(); b = socket.create_connection(("127.0.0.1", 4850))
        for p in ((a,b),(b,a)): threading.Thread(target=carry, args=p, daemon=True).start()
threading.Thread(target=proxy, daemon=True).start()
env = dict(os.environ, XDG_STATE_HOME=str(w/"state"), LAGUNE_TOKEN_IN_FILE="1")
subprocess.run([lagune, "login", "http://127.0.0.1:4860", "ada", "x"], input=password+"\n", text=True, check=True, env=env)
f = w/"synced"; f.mkdir()
files = int(sys.argv[4])
for i in range(files):
    if i % 1000 == 0: (f/str(i//1000)).mkdir()
    (f/str(i//1000)/f"{i}").write_text(f"{i} text")
with open(f/"large","wb") as o:
    for _ in range(3000): o.write(os.urandom(1_000_000))
said = open(w/"said","w")
subprocess.Popen([lagune, "sync", f], env=env, stderr=said)
def status(): 
    return json.loads(subprocess.run([lagune,"status","--json"],env=env,capture_output=True,text=True).stdout)
def phase(name, until, least=0):
    t0=time.time(); age=silent=0
    while True:
        s=status(); age=max(age,s["age"] or 0); silent=max(silent,s["silent"] or 0)
        if time.time()-t0>least and until(s): break
        if time.time()-t0>1500: print("TOO LONG"); break
        time.sleep(1)
    said.flush()
    q=[(float(a),int(b)) for a,b in re.findall(r"Q (\S+) (\d+)", open(w/"said").read())]
    q=[b for a,b in q if a>=t0]
    print(f"{sys.platform} {name}: {time.time()-t0:.0f} s, age at most {age}, silent at most {silent}, quiet at most {max(q,default=0)} s, state {s['state']}", flush=True)
synced=lambda s: s["state"]=="synced"
phase("first sync", synced, 5)
phase("idle", lambda s: True, 200)
phase("idle with the check of all files", lambda s: True, 330)
rate[0]=1_000_000
(f/"slow").write_bytes(os.urandom(150_000_000))
phase("large file on a slow line", lambda s: synced(s) and any(c["path"]=="slow" for c in s["recent"]), 5)
