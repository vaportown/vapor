"""Times a program from its start to its first whole frame, 41 times, and leaves out the first."""
import fcntl
import os
import pty
import signal
import struct
import sys
import tempfile
import termios
import time

FRAME = b"\x1b[?2026l"


def once(program, args, home, until):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 80, 800, 600))
    start = time.perf_counter()
    pid = os.fork()
    if pid == 0:
        os.close(master)
        os.login_tty(slave)
        env = {
            "HOME": home,
            "PATH": "/usr/bin:/bin",
            "TERM": "xterm-256color",
            # Nothing answers here, and nothing gets started for another address.
            "VAPOR_DAEMON_URL": "http://127.0.0.1:1",
        }
        os.execve(program, [program, *args], env)
    os.close(slave)
    seen = b""
    took = None
    while True:
        try:
            part = os.read(master, 65536)
        except OSError:
            part = b""
        if not part:
            break
        seen += part
        if took is None and until in seen:
            took = (time.perf_counter() - start) * 1000
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
    os.waitpid(pid, 0)
    os.close(master)
    if took is None:
        sys.exit(f"No frame came: {seen[-2000:]!r}")
    return took


def times(name, program, args, until):
    with tempfile.TemporaryDirectory() as home:
        once(program, args, home, until)
        all_of_them = sorted(once(program, args, home, until) for _ in range(40))
    print(f"{name}: middle {all_of_them[20]:.2f} ms, 95% within {all_of_them[37]:.2f} ms", flush=True)


program = os.path.abspath(sys.argv[1])
times("PERF_NOTE vapor version", program, ["version"], b"vapor ")
times("PERF_NOTE vapor home", program, ["home"], FRAME)
