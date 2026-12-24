#!/usr/bin/env python3
"""The real app, without a window, next to a phone that sends to it.

Usage: app_e2e.py BUILD_DIR PICTURE.png
"""
import json, os, subprocess, sys, tempfile, time

BUILD, PICTURE = (os.path.abspath(a) for a in sys.argv[1:3])
if os.environ.get("HOOT_NS") != "1":
    os.execvpe("unshare", ["unshare", "--user", "--map-root-user", "--net", "--", sys.executable, __file__, BUILD, PICTURE],
               {**os.environ, "HOOT_NS": "1"})


def ip(*a):
    subprocess.run(["ip", *a], check=True)


ip("link", "set", "lo", "up")
ip("link", "add", "owa", "type", "veth", "peer", "name", "owb")
for n in ("owa", "owb"):
    open(f"/proc/sys/net/ipv6/conf/{n}/accept_dad", "w").write("0")
    ip("link", "set", n, "up")
time.sleep(0.5)
with tempfile.TemporaryDirectory(dir=os.path.expanduser("~/.cache")) as root:
    open(f"{root}/IMG_2041.HEIC", "wb").write(os.urandom(4_200_000))
    env = {**os.environ, "XDG_STATE_HOME": f"{root}/s", "HOOT_FILM": PICTURE,
           "HOOT_BRIDGE_ARGS": f"--test-iface owb --name my-laptop --dir {root}/in"}
    app = subprocess.Popen([f"{BUILD}/hoot"], env=env)
    phone = subprocess.Popen([f"{BUILD}/hoot-bridge", "bridge", "--test-iface", "owa", "--name", "Jane’s iPhone", "--dir", f"{root}/p", f"{root}/IMG_2041.HEIC"],
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env={**os.environ, "XDG_STATE_HOME": f"{root}/ps"})
    seen = []
    for line in phone.stdout:
        e = json.loads(line)
        seen.append(e["event"])
        if e["event"] == "device":
            assert e["name"] == "my-laptop"
            phone.stdin.write(json.dumps({"cmd": "send", "device": e["id"]}) + "\n")
            phone.stdin.flush()
        if e["event"] == "waiting":
            break
    time.sleep(3)
    tick = os.sysconf("SC_CLK_TCK")
    cpu = lambda: sum(map(int, open(f"/proc/{app.pid}/stat").read().rsplit(")", 1)[1].split()[11:13])) / tick
    a = cpu(); time.sleep(3); b = cpu()
    assert app.poll() is None, "the app ended"
    kids = subprocess.run(["pgrep", "-P", str(app.pid)], capture_output=True, text=True).stdout.split()
    print(f"ok   the app is found and asked; {100 * (b - a) / 3:.0f}% CPU with pictures being taken")
    app.kill(); app.wait()
    time.sleep(1.5)
    assert kids and not any(os.path.exists(f"/proc/{k}") for k in kids), "the bridge outlived a killed app"
    print("ok   the bridge goes when the app is killed")
    phone.stdin.close(); phone.wait(5)
