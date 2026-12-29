"""A line between a device and the server, which a file controls. usage: proxy.py <port> <port of the server> <file>
pass | hold (no answer) | hold-but-health | hold-503 (/health says 503) | delay <seconds> | rate <bytes per second>"""
import socket, sys, threading, time
listen, target, control = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
lock, free = threading.Lock(), 0.0
def mode():
    try: return open(control).read().split() or ["pass"]
    except FileNotFoundError: return ["pass"]
def take(count, rate):
    global free
    with lock:
        free = max(free, time.time()) + count / rate
        end = free
    time.sleep(max(0, end - time.time()))
def carry(source, sink, is_answer, is_health):
    try:
        is_first = True
        while True:
            data = source.recv(1400 if mode()[0] == "rate" else 65536)
            if not data: break
            while is_answer and mode()[0].startswith("hold") and not (mode()[0] == "hold-but-health" and is_health): time.sleep(.2)
            now = mode()
            if now[0] == "delay" and is_answer and is_first: time.sleep(float(now[1]))
            if now[0] == "rate": take(len(data), float(now[1]))
            sink.sendall(data)
            is_first = not is_answer
    except OSError: pass
    for end in (sink, source):
        try: end.shutdown(socket.SHUT_RDWR)
        except OSError: pass
def serve(device):
    try:
        start = device.recv(65536, socket.MSG_PEEK)
        is_health = start.startswith(b"GET /health")
        if is_health and mode()[0] == "hold-503":
            device.recv(65536)
            device.sendall(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot ready")
            return device.close()
        server = socket.create_connection(("127.0.0.1", target))
    except OSError: return device.close()
    threading.Thread(target=carry, args=(device, server, False, is_health), daemon=True).start()
    carry(server, device, True, is_health)
door = socket.socket(); door.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); door.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 65536)
door.bind(("127.0.0.1", listen)); door.listen(64)
while True: threading.Thread(target=serve, args=(door.accept()[0],), daemon=True).start()
