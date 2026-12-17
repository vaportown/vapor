# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the packaged CLI, session helper and daemon with synthetic data in a real terminal."""
import errno
import fcntl
import http.client
import http.server
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time


BINARIES = Path(sys.argv[1]).resolve()


def read_until(master, marker, timeout=8):
    deadline = time.monotonic() + timeout
    received = bytearray()
    while marker not in received:
        left = deadline - time.monotonic()
        assert left > 0, ('terminal did not show', marker, bytes(received[-120:]))
        if select.select([master], [], [], left)[0]:
            received.extend(os.read(master, 16384))
            del received[:-65536]


def own_terminal():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


def quit_terminal(master, terminal):
    os.write(master, b'\x03')
    deadline = time.monotonic() + 8
    while terminal.poll() is None:
        assert time.monotonic() < deadline, 'terminal did not shut down'
        if select.select([master], [], [], .05)[0]:
            try:
                os.read(master, 16384)
            except OSError as error:
                # Linux PTYs signal EIO when the slave has closed.
                if error.errno != errno.EIO:
                    raise
    assert terminal.returncode == 0, terminal.returncode


def exercise_pending_read(root):
    """Keep typing and quitting available while both Rex and Forum are waiting."""
    # Exercise the older transport without an installed session helper.
    binary = shutil.copy2(BINARIES / 'vapor', root)
    requested = threading.Event()
    release = threading.Event()
    monitor, child = socket.socketpair()
    monitor.settimeout(3)
    rex = root / 'rex'
    rex.write_text(f"""#!{sys.executable}
import os, select, sys
assert sys.argv[1:] == ['open', 'https://example.invalid/reset']
os.write({child.fileno()}, b'T' if any(map(os.isatty, range(3))) else b'O')
select.select([{child.fileno()}], [], [], 12)
""")
    rex.chmod(0o700)

    class Fixture(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path == '/v1/tasks':
                body = [dict(id='sample', title='PENDINGTITLE', prompt='Example', project='sample',
                             provider='codex', cwd='/sample', rex_session='demo', state='working',
                             headline='Reading', created_at_secs=1, updated_at_secs=1)]
            elif self.path == '/v1/snapshot':
                pool = dict(id='demo', label='EXAMPLEACCOUNT', provider='codex', readiness='ready',
                            active_sessions=0, active_frontier_sessions=0, supports_images=False,
                            usage=dict(observed_at_secs=1, groups=[], earned_reset_available=True))
                body = dict(generated_at_secs=1, accounts=[pool], leases=[],
                            metadata={'reset_url:demo': 'https://example.invalid/reset'})
            elif self.path.startswith('/v1/forum?'):
                requested.set()
                release.wait(timeout=12)
                return
            else:
                self.send_error(404)
                return
            encoded = json.dumps(body).encode()
            self.send_response(200)
            self.send_header('Content-Length', str(len(encoded)))
            self.end_headers()
            self.wfile.write(encoded)

    with http.server.ThreadingHTTPServer(('127.0.0.1', 0), Fixture) as server:
        worker = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': .05}, daemon=True)
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 35, 135, 0, 0))
        env = dict(HOME=str(root), PATH=str(root), TERM='xterm-256color', REX_SESSION='fixture',
                   VAPOR_DAEMON_URL=f'http://127.0.0.1:{server.server_port}')
        terminal = subprocess.Popen([binary, 'tui', '--no-graphics'], cwd=root, env=env,
                                    stdin=slave, stdout=slave, stderr=slave, preexec_fn=own_terminal,
                                    pass_fds=(child.fileno(),))
        child.close()
        os.close(slave)
        # The socket already listens. Fork before starting any Python worker.
        worker.start()
        try:
            read_until(master, b'PENDINGTITLE')
            os.write(master, b'2')
            read_until(master, b'EXAMPLEACCOUNT')
            os.write(master, b'rr3')
            deadline = time.monotonic() + 5
            while not requested.wait(timeout=.01):
                assert time.monotonic() < deadline, 'Forum read never started'
                if select.select([master], [], [], 0)[0]:
                    os.read(master, 65536)
            os.write(master, b'nDRAFTMARKER')
            read_until(master, b'DRAFTMARKER', timeout=3)
            assert monitor.recv(1) == b'O', 'Rex inherited the terminal'
            quit_terminal(master, terminal)
            assert monitor.recv(1) == b'', 'Rex replayed the request or outlived the terminal'
        finally:
            monitor.close()
            release.set()
            os.close(master)
            if terminal.poll() is None:
                terminal.kill()
                terminal.wait(timeout=5)
            server.shutdown()
            worker.join(timeout=5)
            assert not worker.is_alive()


def exercise_terminal(root, env, cli, endpoint, provider):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 35, 135, 0, 0))
    terminal = subprocess.Popen([BINARIES / 'vapor'], cwd=root, env=env,
                                stdin=slave, stdout=slave, stderr=slave, preexec_fn=own_terminal)
    os.close(slave)
    try:
        read_until(master, b'ORIGINALTITLE')
        assert cli('tasks', 'rename', 'session-demo', 'Manual').returncode != 0
        # A terminal sends only changed cells. Moving from Working through
        # Thinking changes every column before the Reading files update.
        # spec[verify session.live.freshness]
        # Send one event at a time. The next event cannot wake the terminal
        # or satisfy an earlier sample. Include the local HTTP round trip.
        samples = []
        for label in ('Thinking', 'Reading files') * 10:
            started = time.monotonic_ns()
            connection = http.client.HTTPConnection(endpoint.removeprefix('http://'), timeout=5)
            try:
                event = dict(type='session_status', session_id='demo-wrapper',
                             activity='working', detail=label)
                connection.request('POST', '/v1/events/emit', json.dumps({'event': event}),
                                   {'Authorization': 'Bearer ' + env['VAPOR_AUTH_TOKEN'],
                                    'Content-Type': 'application/json'})
                assert connection.getresponse().status == 204
            finally:
                connection.close()
            read_until(master, label.encode())
            samples.append((time.monotonic_ns() - started) / 1_000_000)
        median = statistics.median(samples)
        print(f'{provider}: {len(samples)}/20 live events, median {median:.1f} ms, '
              f'p95 {sorted(samples)[18]:.1f} ms, maximum {max(samples):.1f} ms')
        # A full 250 ms idle tick per status caused a visible lag. Allow
        # scheduling outliers on shared runners while catching that delay.
        assert median < 125, (provider, samples)
        children = subprocess.run(['pgrep', '-P', str(terminal.pid)], capture_output=True, text=True, check=True)
        helpers = {int(pid) for pid in children.stdout.split()}
        assert helpers, 'live session helper exited before terminal closed'
        quit_terminal(master, terminal)
        for pid in helpers:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                continue
            raise AssertionError('terminal left an active helper')
    finally:
        os.close(master)
        if terminal.poll() is None:
            terminal.terminate()
            try:
                terminal.wait(timeout=6)
            except subprocess.TimeoutExpired:
                terminal.kill()
                terminal.wait(timeout=6)


def scoped_summary_denial(root):
    # A scoped caller must fail before parsing input or reading the person's credentials.
    for key in ("VAPOR_AUTH_TOKEN", "VAPOR_CLOUD_TOKEN", "VAPOR_SESSION_ID"):
        home = root / key
        home.mkdir()
        denied = subprocess.run(
            [BINARIES / "vapor", "history", "session-summaries", "--query-stdin"],
            input=b"{}", cwd=home, env={"HOME": str(home), "PATH": os.defpath, key: "fixture"},
            capture_output=True, timeout=12,
        )
        assert denied.returncode and not denied.stdout, key
        assert b"requires the person's local client" in denied.stderr, (key, denied.stderr)


def qualify(root, provider):
    scoped_summary_denial(root)
    plugins = root / 'plugins'
    plugins.mkdir()
    sock = root / 'v.sock'
    env = {'USERPROFILE': str(root), 'PATH': str(plugins), 'TERM': 'xterm-256color',
           'VAPOR_DAEMON_URL': 'unix://' + str(sock), 'VAPOR_AUTH_TOKEN': 'surface-test-token'}
    row = dict(id='session-demo', session_id='demo-wrapper', prompt='synthetic', title='ORIGINALTITLE', cwd='', project='Fixture',
               rex_session='', provider=provider, state='working', headline='', created_at_secs=5, updated_at_secs=5)
    (root / 'tasks.json').write_text(json.dumps([row]))
    log = root / 'daemon.log'
    with log.open('wb') as output:
        daemon = subprocess.Popen([BINARIES / 'vapord', '--socket', sock, '--listen', '127.0.0.1:0',
                                   '--state', root / 'pool.json', '--plugins-dir', plugins, '--probe-interval-secs', '0'],
                                  cwd=root, env=env, stdout=subprocess.DEVNULL, stderr=output)
    try:
        deadline = time.monotonic() + 8
        while not (address := re.search(r'listening on (http://127\.0\.0\.1:\d+)', log.read_text())):
            assert time.monotonic() < deadline and daemon.poll() is None, 'synthetic daemon unavailable'
            time.sleep(.025)

        def cli(*args, environment=env):
            return subprocess.run([BINARIES / 'vapor', *args], cwd=root, env=environment,
                                  capture_output=True, timeout=12)

        for endpoint in [env['VAPOR_DAEMON_URL'], address[1]]:
            original = cli('tasks', environment={**env, 'VAPOR_DAEMON_URL': endpoint})
            assert original.returncode == 0 and b'ORIGINALTITLE' in original.stdout, original.stderr
        denied = cli('tasks', environment={**env, 'VAPOR_AUTH_TOKEN': 'wrong'})
        assert denied.returncode != 0 and b'401' in denied.stderr and b'ORIGINALTITLE' not in denied.stdout
        exercise_terminal(root, env, cli, address[1], provider)
    finally:
        daemon.terminate()
        daemon.wait(timeout=5)


with tempfile.TemporaryDirectory(prefix='vapor-input-') as fixture:
    exercise_pending_read(Path(fixture))
for provider in ('codex', 'claude', 'antigravity'):
    with tempfile.TemporaryDirectory(prefix='vapor-session-') as fixture:
        qualify(Path(fixture), provider)
print('Packaged TCP and Unix reads, live terminal events, denied bearer, and helper cleanup passed.')
