# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""tap.py LOG PROGRAM ...: runs a program in a terminal of its own and writes down every byte
in both directions, with times from the clock that all parts here use.

Each record: one letter (o output, i input, r size, x how it ended), 8 bytes of nanoseconds, 4 bytes of length,
then the bytes. `terminal.py` reads it."""
import fcntl, os, pty, select, signal, struct, sys, termios, time, tty

log = open(sys.argv[1], "wb", buffering=0)


def note(kind, data):
    log.write(kind + struct.pack(">QI", time.monotonic_ns(), len(data)) + data)


def size():
    return fcntl.ioctl(0, termios.TIOCGWINSZ, bytes(8))


wake_r, wake_w = os.pipe()
os.set_blocking(wake_w, False)
os.set_blocking(wake_r, False)
signal.set_wakeup_fd(wake_w)
signal.signal(signal.SIGWINCH, lambda *_: None)
signal.signal(signal.SIGHUP, lambda *_: os.kill(pid, signal.SIGHUP))  # The tab closes. The program ends first, and then this one.
now = size()
sized_r, sized_w = os.pipe()
pid, inner = pty.fork()
if pid == 0:
    os.read(sized_r, 1)  # Only the other side sets the size. From here it could undo a newer one.
    signal.signal(signal.SIGWINCH, signal.SIG_DFL)
    os.execvp(sys.argv[2], sys.argv[2:])
fcntl.ioctl(inner, termios.TIOCSWINSZ, now)
os.write(sized_w, b".")
note(b"r", now)
old = termios.tcgetattr(0)
tty.setraw(0)
status = 0
try:
    open_in = True
    while True:
        ready, _, _ = select.select([inner, wake_r] + ([0] if open_in else []), [], [])
        if wake_r in ready:
            os.read(wake_r, 512)
            if size() != now:
                now = size()
                note(b"r", now)
                fcntl.ioctl(inner, termios.TIOCSWINSZ, now)
        if inner in ready:
            try:
                d = os.read(inner, 1 << 16)
            except OSError:
                d = b""
            if not d:
                break
            note(b"o", d)
            view = memoryview(d)
            try:
                while view:
                    view = view[os.write(1, view):]
            except OSError:
                pass  # Nobody looks any more.
        if 0 in ready:
            try:
                d = os.read(0, 1 << 16)
            except OSError:
                d = b""
            if not d:
                open_in = False
                os.kill(pid, signal.SIGHUP)
                continue
            note(b"i", d)
            view = memoryview(d)
            while view:
                view = view[os.write(inner, view):]
finally:
    try:
        termios.tcsetattr(0, termios.TCSANOW, old)
    except termios.error:
        pass
    _, status = os.waitpid(pid, 0)
    note(b"x", str(status).encode())
sys.exit(os.waitstatus_to_exitcode(status) & 255)
