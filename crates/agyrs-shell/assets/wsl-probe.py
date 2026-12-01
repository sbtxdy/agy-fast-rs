# Read-only environment checks inside the selected WSL distribution.
import json
import os
import re
import shutil
import subprocess
import sys


def fail(code, hint):
    print(json.dumps({"failure": {"error_code": code, "hint": hint}}))
    sys.exit(0)


def read_drive_mounts():
    # mountinfo escapes tabs, spaces, newlines and backslashes as octal.
    def decode(field):
        return re.sub(r"\\([0-7]{3})", lambda m: chr(int(m.group(1), 8)), field)

    drives = {}
    with open("/proc/self/mountinfo", encoding="utf-8", errors="surrogateescape") as mounts:
        for line in mounts:
            lhs, rhs = line.rstrip("\n").split(" - ", 1)
            fs, source, options = rhs.split(" ", 2)
            if fs != "drvfs" and not (fs == "9p" and "aname=drvfs;" in options):
                continue
            fields = lhs.split(" ")
            source, path = decode(source), decode(fields[4])
            # Collect standard whole-drive automounts; ignore custom bind/subdirectory mounts (e.g. Docker/DevContainer).
            if not re.fullmatch(r"[A-Za-z]:\\", source) or fields[3] != "/":
                continue
            letter = source[0].lower()
            if os.path.basename(path) != letter or letter in drives:
                continue
            drives[letter] = path
    roots = {os.path.dirname(path) for path in drives.values()}
    mount_root = next(iter(roots)) if len(roots) == 1 else None
    return drives, mount_root


cwd, detail = sys.argv[1:]
drives, mount_root = read_drive_mounts()
if re.match(r"^[A-Za-z]:[\\/]", cwd):
    mount = drives.get(cwd[0].lower())
    if not mount:
        fail("INVALID_CWD", "This Windows drive is not mounted in the selected WSL distribution.")
    cwd = os.path.join(mount, cwd[3:].replace("\\", "/"))
try:
    os.chdir(cwd)
    cwd = os.getcwd()
except OSError:
    fail("INVALID_CWD", "Set cwd to an existing, accessible directory in the selected WSL distribution.")

required = ["/bin/bash", "/usr/bin/systemd-run", "/usr/bin/systemctl"]
for path in required:
    if not os.access(path, os.X_OK):
        fail("WSL_BASH_NOT_FOUND" if path == "/bin/bash" else "WSL_JOB_CONTROL_UNAVAILABLE",
             "The selected WSL distribution needs " + path + ".")
if not os.path.isfile("/sys/fs/cgroup/cgroup.controllers"):
    fail("WSL_JOB_CONTROL_UNAVAILABLE", "Enable systemd with cgroup v2 in the selected WSL distribution.")
try:
    launcher = subprocess.run(["/usr/bin/systemd-run", "--expand-environment=no", "--version"],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=4)
    if launcher.returncode:
        fail("WSL_JOB_CONTROL_UNAVAILABLE", "Use systemd-run with --expand-environment=no support (systemd 254 or newer).")
    manager = subprocess.run(["/usr/bin/systemctl", "--user", "show", "--property=Version", "--value"],
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, timeout=4)
except (OSError, subprocess.TimeoutExpired):
    fail("WSL_JOB_CONTROL_UNAVAILABLE", "The systemd user manager and systemd-run must respond in the selected distribution.")
if manager.returncode or not manager.stdout.strip():
    fail("WSL_JOB_CONTROL_UNAVAILABLE", "Enable the systemd user manager for the default WSL user.")

info = {"distro": os.environ.get("WSL_DISTRO_NAME"), "cwd": cwd,
        "home": os.environ.get("HOME"), "mountRoot": mount_root, "drives": drives}
if detail == "doctor":
    info.update(kernel=os.uname().release,
                interop=bool(os.environ.get("WSL_INTEROP")),
                systemd_user=manager.stdout.strip(), cgroup_version=2,
                tools={name: shutil.which(name) for name in
                       ("bash", "git", "node", "npm", "gcc", "make", "python3", "systemd-run", "systemctl")})
print(json.dumps(info))
