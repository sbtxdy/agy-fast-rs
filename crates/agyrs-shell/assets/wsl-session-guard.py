import base64, os, select, shutil, subprocess, sys, time

uid = str(os.getuid())
watched = set()
SYSTEMCTL_TIMEOUT_SECS = 5


def emit(line):
    os.write(1, (line + "\n").encode("utf-8"))


def scope_active(unit):
    try:
        r = subprocess.run(
            ["/usr/bin/systemctl", "--user", "--quiet", "is-active", unit + ".scope"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=SYSTEMCTL_TIMEOUT_SECS,
        )
        return r.returncode == 0
    except (subprocess.TimeoutExpired, OSError):
        return None


def scope_state(unit):
    try:
        r = subprocess.run(
            [
                "/usr/bin/systemctl",
                "--user",
                "show",
                "--property=ActiveState",
                "--value",
                unit + ".scope",
            ],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=SYSTEMCTL_TIMEOUT_SECS,
        )
        return r.returncode, r.stdout.decode("utf-8", "replace").strip()
    except (subprocess.TimeoutExpired, OSError):
        return 1, ""


def cleanup_runtime(unit):
    shutil.rmtree("/run/user/" + uid + "/" + unit, ignore_errors=True)


emit("ready")
buf = b""
last_poll = time.monotonic()

while True:
    timeout = 0.25 if watched else 5.0
    rlist, _, _ = select.select([0], [], [], timeout)
    if rlist:
        chunk = os.read(0, 4096)
        if not chunk:
            break
        buf += chunk
        while b"\n" in buf:
            raw, buf = buf.split(b"\n", 1)
            line = raw.decode("utf-8", "replace").strip()
            if not line:
                continue
            parts = line.split(" ")
            cmd = parts[0]
            if cmd == "WATCH" and len(parts) == 2:
                u = parts[1]
                active = scope_active(u)
                if active is True:
                    watched.add(u)
                    emit("RETAINED " + u)
                elif active is False:
                    watched.discard(u)
                    cleanup_runtime(u)
                    emit("STOPPED " + u)
                else:
                    watched.add(u)
            elif cmd == "CWD" and len(parts) == 3:
                seq = parts[1]
                try:
                    target = base64.b64decode(parts[2]).decode("utf-8", "surrogateescape")
                    os.chdir(target)
                    real = os.getcwd()
                    emit(
                        "REPLY "
                        + seq
                        + " 0 "
                        + base64.b64encode(real.encode("utf-8", "surrogateescape")).decode("ascii")
                    )
                except (OSError, ValueError):
                    emit("REPLY " + seq + " 1")
                finally:
                    try:
                        os.chdir("/")
                    except OSError:
                        pass
            elif cmd == "STATE" and len(parts) == 3:
                seq, u = parts[1], parts[2]
                rc, st = scope_state(u)
                if rc == 0 and st in ("inactive", "failed"):
                    watched.discard(u)
                    cleanup_runtime(u)
                emit(f"REPLY {seq} {rc} {st}")
            elif cmd == "GRACE" and len(parts) == 3:
                seq, u = parts[1], parts[2]
                try:
                    os.makedirs("/run/user/" + uid + "/" + u + "/grace", mode=0o700, exist_ok=True)
                    r = subprocess.run(
                        [
                            "/usr/bin/systemctl",
                            "--user",
                            "kill",
                            "--kill-whom=all",
                            "--signal=SIGTERM",
                            u + ".scope",
                        ],
                        stdin=subprocess.DEVNULL,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=SYSTEMCTL_TIMEOUT_SECS,
                    )
                    rc = r.returncode
                except (subprocess.TimeoutExpired, OSError):
                    rc = 1
                emit(f"REPLY {seq} {rc}")
            elif cmd == "STOP" and len(parts) == 3:
                seq, u = parts[1], parts[2]
                try:
                    subprocess.run(
                        ["/usr/bin/systemctl", "--user", "stop", u + ".scope"],
                        stdin=subprocess.DEVNULL,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=SYSTEMCTL_TIMEOUT_SECS,
                    )
                except (subprocess.TimeoutExpired, OSError):
                    emit(f"REPLY {seq} 1 ")
                    continue
                rc, st = scope_state(u)
                if rc == 0 and st in ("inactive", "failed"):
                    watched.discard(u)
                    cleanup_runtime(u)
                emit(f"REPLY {seq} {rc} {st}")
    if watched and (time.monotonic() - last_poll) >= 0.25:
        last_poll = time.monotonic()
        for u in list(watched):
            if scope_active(u) is False:
                watched.discard(u)
                cleanup_runtime(u)
                emit("STOPPED " + u)
