# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the packaged CLI, session helper and daemon with synthetic data in a real terminal."""
import errno
import fcntl
import http.client
import json
import os
from pathlib import Path
import pty
import re
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time


BINARIES = Path(sys.argv[1]).resolve()


def read_until(master, marker):
    deadline = time.monotonic() + 8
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


def exercise_terminal(root, env, cli, endpoint):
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
        for label in ('Thinking', 'Reading files'):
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
        children = subprocess.run(['pgrep', '-P', str(terminal.pid)], capture_output=True, text=True, check=True)
        helpers = {int(pid) for pid in children.stdout.split()}
        assert helpers, 'live session helper exited before terminal closed'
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


def qualify(root):
    scoped_summary_denial(root)
    plugins = root / 'plugins'
    plugins.mkdir()
    sock = root / 'v.sock'
    env = {'USERPROFILE': str(root), 'PATH': str(plugins), 'TERM': 'xterm-256color',
           'VAPOR_DAEMON_URL': 'unix://' + str(sock), 'VAPOR_AUTH_TOKEN': 'surface-test-token'}
    row = dict(id='session-demo', session_id='demo-wrapper', prompt='synthetic', title='ORIGINALTITLE', cwd='', project='Fixture',
               rex_session='', provider='codex', state='working', headline='', created_at_secs=5, updated_at_secs=5)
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
        exercise_terminal(root, env, cli, address[1])
    finally:
        daemon.terminate()
        daemon.wait(timeout=5)


with tempfile.TemporaryDirectory(prefix='vapor-session-') as fixture:
    qualify(Path(fixture))
print('Packaged TCP and Unix reads, live terminal events, denied bearer, and helper cleanup passed.')
