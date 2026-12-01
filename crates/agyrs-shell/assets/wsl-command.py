"""Read one exact command frame. The remaining pipe is the caller's stdin."""
import os
import signal
import sys
import tempfile
import time

cwd, size, login, merge, job_name, max_grace_ms = sys.argv[1:]
if merge == "1":
    os.dup2(1, 2)
os.chdir(cwd)

# Buffered input could prefetch and lose the first bytes of the caller's stdin.
remaining = int(size)
source = bytearray()
while remaining:
    chunk = os.read(0, min(65536, remaining))
    if not chunk:
        sys.exit("WSL command frame ended before its source arrived.")
    source.extend(chunk)
    remaining -= len(chunk)


def exec_bash():
    flags = "-lc" if login == "1" else "-c"
    if len(source) < 120 * 1024:
        os.execv("/bin/bash", ["bash", flags, "--", bytes(source)])
    # Linux also limits each argv element. Keep very long sources in an anonymous
    # file, with a sentinel so command substitution retains trailing newlines.
    script = tempfile.TemporaryFile()
    script.write(source)
    script.write(b".")
    script.seek(0)
    fd = script.fileno()
    os.set_inheritable(fd, True)
    evaluate = (f'BASH_EXECUTION_STRING=$(</proc/self/fd/{fd}) && exec {fd}<&- && '
                'BASH_EXECUTION_STRING=${BASH_EXECUTION_STRING%.} && builtin eval -- "$BASH_EXECUTION_STRING"')
    os.execv("/bin/bash", ["bash", flags, "--", evaluate])


def other_scope_members(group):
    with open(os.path.join(group, "cgroup.procs")) as members:
        if any(int(pid) != os.getpid() for pid in members):
            return True
    # A delegated subgroup has its own cgroup.procs; its populated count includes nested subgroups.
    with os.scandir(group) as entries:
        for entry in entries:
            if entry.is_dir():
                try:
                    with open(os.path.join(entry.path, "cgroup.events")) as events:
                        if "populated 1\n" in events:
                            return True
                except FileNotFoundError:
                    continue
    return False


# wsl.exe closes its output relay when its direct guest exits. Keep this process
# alive during a requested stop while Bash and its workers write the original pipes.
signal.signal(signal.SIGTERM, signal.SIG_IGN)
child = os.fork()
if child == 0:
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    exec_bash()
del source
os.close(0)
# Other group signals belong to the command. The host marks an explicit graceful stop.
signal.pthread_sigmask(signal.SIG_BLOCK, signal.valid_signals() -
                       {signal.SIGCHLD, signal.SIGTERM, signal.SIGKILL, signal.SIGSTOP})
_, status = os.waitpid(child, 0)
# The host creates the marker before sending TERM. Bash can receive the signal
# and exit before systemd reaches its parent in the same scope.
if os.path.isdir(os.path.join("/run/user", str(os.getuid()), job_name, "grace")):
    group = None
    deadline = time.monotonic() + int(max_grace_ms) / 1000
    while time.monotonic() < deadline:
        try:
            if group is None:
                with open("/proc/self/cgroup") as membership:
                    group = next(line[3:].rstrip("\n") for line in membership if line.startswith("0::"))
            if not other_scope_members("/sys/fs/cgroup" + group):
                break
        except (OSError, StopIteration):
            # Keep the relay until we confirm an empty tree or the host stops the scope.
            pass
        time.sleep(0.025)
# wsl.exe exposes both normal exit codes and terminating signal numbers to Windows.
os._exit(os.WEXITSTATUS(status) if os.WIFEXITED(status) else os.WTERMSIG(status))
