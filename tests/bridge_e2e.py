#!/usr/bin/env python3
"""Three bridges on a virtual network exchange files over the real protocol.

Needs no radio, phone or root: it re-runs itself in a private network
namespace. Usage: bridge_e2e.py PATH_TO_OWLY
"""
import hashlib, json, os, queue, subprocess, sys, tempfile, threading, time

OWLY = os.path.abspath(sys.argv[1])
if os.environ.get("HOOT_NS") != "1":
    os.execvpe("unshare", ["unshare", "--user", "--map-root-user", "--net", "--", sys.executable, __file__, OWLY],
               {**os.environ, "HOOT_NS": "1"})


def ip(*a):
    subprocess.run(["ip", *a], check=True)


NAMES = ("owa", "owb", "owc")
ip("link", "set", "lo", "up")
ip("link", "add", "sw", "type", "bridge", "mcast_snooping", "0", "forward_delay", "0")
ip("link", "set", "sw", "up")
for n in NAMES:
    ip("link", "add", n, "type", "veth", "peer", "name", n + "x")
    open(f"/proc/sys/net/ipv6/conf/{n}/accept_dad", "w").write("0")
    ip("link", "set", n + "x", "master", "sw", "up")
    ip("link", "set", n, "up")
time.sleep(1)


class Bridge:
    def __init__(self, iface, name, root, *args):
        self.dir = f"{root}/{name}"
        self.name = name
        env = {**os.environ, "XDG_STATE_HOME": f"{root}/{name}-state"}
        self.p = subprocess.Popen([OWLY, "bridge", "--test-iface", iface, "--name", name, "--dir", self.dir, *args],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env, text=True)
        self.q = queue.Queue()
        self.seen = []
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.p.stdout:
            self.q.put(json.loads(line))
        self.q.put(None)

    def cmd(self, cmd, **kw):
        self.p.stdin.write(json.dumps({"cmd": cmd, **kw}) + "\n")
        self.p.stdin.flush()

    def wait(self, event, timeout=20, **match):
        end = time.time() + timeout
        while True:
            try:
                e = self.q.get(timeout=max(0.01, end - time.time()))
            except queue.Empty:
                raise AssertionError(f"{self.name}: no {event} {match}; saw {self.seen[-6:]}")
            assert e is not None, f"{self.name} exited; saw {self.seen[-6:]}"
            self.seen.append(e)
            if e["event"] == event and all(e[k] == v for k, v in match.items()):
                return e

    def quiet(self, event, seconds):
        end = time.time() + seconds
        while time.time() < end:
            try:
                e = self.q.get(timeout=max(0.01, end - time.time()))
            except queue.Empty:
                return
            self.seen.append(e)
            assert e["event"] != event, e


def digest(p):
    return hashlib.sha256(open(p, "rb").read()).hexdigest()


def ok(what):
    print(f"ok   {what}", flush=True)


def has(b, name):
    return b.wait("device", on=True, name=name)["id"]


def moving(b, id):
    while b.wait("progress", id=id)["done"] == 0:
        pass


with tempfile.TemporaryDirectory(dir=os.path.expanduser("~/.cache")) as root:
    big, small, other = f"{root}/big one.bin", f"{root}/small.txt", f"{root}/other.bin"
    open(big, "wb").write(os.urandom(200 << 20))
    open(other, "wb").write(os.urandom(120 << 20))
    open(small, "w").write("hello\n")

    laptop = Bridge("owb", "laptop", root, "--visible", "600")
    phone = Bridge("owa", "phone", root, big, small)
    tablet = Bridge("owc", "tablet", root, "--visible", "0")
    assert laptop.wait("hello")["text"] == laptop.dir
    v = laptop.wait("visible", on=True)
    assert 595 <= v["seconds"] <= 600 and v["name"] == "laptop"
    ok("visible for ten minutes from the start")

    p = phone.wait("files")
    assert (p["count"], p["total"]) == (2, (200 << 20) + 6), p
    assert [f["name"] for f in p["files"]] == ["big one.bin", "small.txt"]
    phone.cmd("add", paths=[small, other, f"{root}/missing"])
    assert "missing" in phone.wait("notice")["text"]
    p = phone.wait("files")
    assert [f["name"] for f in p["files"]] == ["big one.bin", "small.txt", "other.bin"], p
    phone.cmd("remove", file=p["files"][2]["id"])
    p = phone.wait("files")
    assert [f["name"] for f in p["files"]] == ["big one.bin", "small.txt"]
    ok("files can be added once each, and removed")

    to = has(phone, "laptop")
    ok("the device is found")

    phone.cmd("send", device=to)
    out = phone.wait("waiting", device=to)["id"]
    a = laptop.wait("asking")
    assert (a["name"], a["title"], a["count"], a["total"], a["seconds"]) == ("phone", "big one.bin", 2, p["total"], 15), a
    assert laptop.wait("asking")["seconds"] < 15
    ok("the request says who, what and how big, and counts down")

    laptop.cmd("answer", id=a["id"], accept=True)
    done = laptop.wait("done", id=a["id"], timeout=40)
    phone.wait("done", id=out)
    for side in (laptop, phone):
        steps = [e for e in side.seen if e["event"] == "progress"]
        values = [e["done"] for e in steps]
        assert len(steps) >= 4 and values == sorted(values), values
        assert all(e["done"] <= e["total"] for e in steps if e["total"]), steps[-1]
        assert steps[-1]["rate"] > 0
    assert done["count"] == 2 and done["title"] == "big one.bin"
    assert digest(f"{laptop.dir}/big one.bin") == digest(big)
    assert open(f"{laptop.dir}/small.txt").read() == "hello\n"
    ok("both files arrive intact, with progress")

    # Two devices send here at once, both a file with the same name.
    phone.cmd("clear")
    phone.cmd("add", paths=[other])
    tablet.cmd("add", paths=[other])
    phone.cmd("send", device=to)
    tablet.cmd("send", device=has(tablet, "laptop"))
    first, second = laptop.wait("asking"), None
    while second is None or second["id"] == first["id"]:
        second = laptop.wait("asking")
    assert {first["name"], second["name"]} == {"phone", "tablet"}
    for e in (first, second):
        laptop.cmd("answer", id=e["id"], accept=True)
    start = len(laptop.seen)
    laptop.wait("done", timeout=40)
    laptop.wait("done", timeout=40)
    order = [e["id"] for e in laptop.seen[start:] if e["event"] == "progress"]
    switches = sum(a != b for a, b in zip(order, order[1:]))
    assert switches >= 3, order
    got = [f for f in os.listdir(laptop.dir) if f.startswith("other")]
    assert len(got) == 2 and all(digest(f"{laptop.dir}/{f}") == digest(other) for f in got), got
    phone.wait("done")
    tablet.wait("done")
    ok("two devices can send here at the same time")

    # One sends to two at once. Asking twice sends once.
    phone.cmd("visible", seconds=0)
    laptop.cmd("add", paths=[big])
    a, b = None, None
    ids = {}
    while len(ids) < 2:
        e = laptop.wait("device", on=True)
        ids[e["name"]] = e["id"]
    for id in (ids["phone"], ids["tablet"], ids["phone"]):
        laptop.cmd("send", device=id)
    for b in (phone, tablet):
        a = b.wait("asking", name="laptop")
        b.cmd("answer", id=a["id"], accept=True)
    start = len(laptop.seen)
    for b in (phone, tablet):
        b.wait("done", incoming=True, timeout=40)
        assert digest(f"{b.dir}/big one.bin") == digest(big)
    laptop.wait("done", incoming=False)
    laptop.wait("done", incoming=False)
    order = [e["device"] for e in laptop.seen[start:] if e["event"] == "progress"]
    assert set(order) == {ids["phone"], ids["tablet"]}
    phone.quiet("asking", 1)
    ok("one can send to two devices at the same time")
    laptop.cmd("clear")

    def offer():
        phone.cmd("send", device=to)
        o = phone.wait("waiting")["id"]
        return laptop.wait("asking", name="phone")["id"], o

    i, _ = offer()
    laptop.cmd("answer", id=i, accept=False)
    phone.wait("declined")
    ok("a decline reaches the sender")

    i, o = offer()
    phone.cmd("cancel", id=o)
    phone.wait("cancelled", id=o)
    laptop.wait("withdrawn", id=i)
    ok("a request the sender takes back goes away")

    before = sorted(os.listdir(laptop.dir))
    i, o = offer()
    laptop.cmd("answer", id=i, accept=True)
    moving(laptop, i)
    laptop.cmd("cancel", id=i)
    laptop.wait("cancelled", id=i)
    phone.wait("failed", id=o)
    time.sleep(0.5)
    assert sorted(os.listdir(laptop.dir)) == before
    ok("the receiver can cancel, and nothing half-done is kept")

    i, o = offer()
    laptop.cmd("answer", id=i, accept=True)
    moving(laptop, i)
    phone.cmd("cancel", id=o)
    phone.wait("cancelled", id=o)
    laptop.wait("failed", id=i)
    ok("the sender can cancel")

    i, o = offer()
    laptop.cmd("answer", id=i, accept=True)
    moving(laptop, i)
    laptop.cmd("hide")
    laptop.wait("done", id=i, timeout=40)
    laptop.wait("visible", on=False)
    laptop.wait("radio", title="off")
    phone.wait("done", id=o)
    ok("hiding lets a running transfer finish, then stops the radio")

    laptop.cmd("visible", seconds=2)
    laptop.wait("visible", on=True)
    laptop.wait("visible", on=False, timeout=5)
    laptop.wait("radio", title="off")
    ok("being visible runs out")

    for b in (laptop, phone, tablet):
        b.p.stdin.close()
        assert b.p.wait(timeout=5) == 0
    ok("closing the app ends the bridge")
