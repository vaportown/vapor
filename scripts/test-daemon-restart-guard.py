# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise the CLI against an isolated legacy host and a recording service manager."""
import errno
import json
import os
import pathlib
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

binary = pathlib.Path(sys.argv[1]).resolve(strict=True)
requests = []
routes = {}


class Host(BaseHTTPRequestHandler):
    def do_GET(self):
        requests.append(self.path)
        if self.path == '/v2/meta' and self.server.replace_after_meta is not None:
            self.server.replace_after_meta.write_text('4294967295\n')
        status, payload = routes.get(self.path, (404, {}))
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *_):
        pass


with tempfile.TemporaryDirectory(prefix='vapor-restart-guard-') as temp, ThreadingHTTPServer(('127.0.0.1', 0), Host) as server:
    root = pathlib.Path(temp)
    server.replace_after_meta = None
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    for manager in ('systemctl', 'launchctl'):
        stub = root / manager
        stub.write_text("""#!/bin/sh
if [ -f "$RESTART_LOG.pid" ]; then IFS= read -r MANAGED_PID < "$RESTART_LOG.pid"; fi
case "$*" in
  *print*|*show*)
    if [ -f "$RESTART_LOG.sequence" ]; then
      echo observed >> "$RESTART_LOG.reads"
      n=$(wc -l < "$RESTART_LOG.reads")
      row=$(sed -n "${n##* }p" "$RESTART_LOG.sequence")
      MANAGED_STATE=${row%%:*}
      MANAGED_PID=${row#*:}
    fi;;
esac
case "$*" in
  *print*)
    case "$MANAGED_STATE" in
      unloaded) echo 'Could not find service "town.vapor.vapord" in domain for user gui' >&2; exit 113;;
      stopped) echo 'synthetic = {'; echo '  state = not running'; echo '}';;
      *) echo 'synthetic = {'; echo "  state = running"; echo "  pid = $MANAGED_PID"; echo '}';;
    esac;;
  *show*) echo LoadState=loaded
    if [ "$MANAGED_STATE" = stopped ]; then echo ActiveState=inactive; echo MainPID=0
    else echo ActiveState=active; echo "MainPID=$MANAGED_PID"; fi;;
  *restart*|*kickstart*|*start*|*bootstrap*|*bootout*) echo "$*" >> "$RESTART_LOG";;
  *) exit 1;;
esac
""")
        stub.chmod(0o700)
    env = dict(PATH=str(root) + os.pathsep + '/usr/bin:/bin', HOME=temp,
               VAPOR_DAEMON_URL=f'http://127.0.0.1:{server.server_port}',
               MANAGED_PID=str(os.getpid()), RESTART_LOG=str(root / 'actions'))
    routes['/v1/health'] = (200, {'status': 'ok', 'version': '0.7.10'})
    routes['/v1/tasks'] = (200, [{'id': 'synthetic', 'title': 'Fixture\x1b[31m', 'state': 'working'}])
    routes['/v1/snapshot'] = (200, {'leases': []})

    def check(allow, words=(), force=False):
        (root / 'actions').unlink(missing_ok=True)
        cmd = [binary, 'daemon', 'restart'] + (['--force'] if force else [])
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=12)
        assert (root / 'actions').exists() == allow, (allow, proc.stderr)
        assert (proc.returncode == 0) == allow, (proc.returncode, proc.stderr)
        assert all(word in proc.stderr.lower() for word in words), proc.stderr
        assert "\x1b" not in proc.stderr, proc.stderr

    # spec[verify update.daemon.restart-when-idle]
    try:
        if sys.platform == 'darwin':
            plist = root / 'Library/LaunchAgents/town.vapor.vapord.plist'
            plist.parent.mkdir(parents=True)
            plist.write_text('<plist><dict/></plist>')
            for state, action in [('running', None), ('stopped', 'kickstart'), ('unloaded', 'bootstrap')]:
                env['MANAGED_STATE'] = state
                log = root / 'actions'
                log.unlink(missing_ok=True)
                proc = subprocess.run([binary, 'daemon', 'start'], env=env, capture_output=True, text=True, timeout=12)
                assert proc.returncode == 0, proc.stderr
                calls = log.read_text().splitlines() if log.exists() else []
                if action is None:
                    assert not calls, calls
                else:
                    assert len(calls) == 1 and calls[0].split()[0] == action and '-k' not in calls[0].split(), calls
            env['MANAGED_STATE'] = 'running'
        check(False, ('1 session', 'job', 'unknown'))
        routes['/v1/tasks'] = (200, [])
        check(False, ('job', 'unknown'))
        routes['/v2/meta'] = (200, {'liveSessions': 0, 'runningJobs': 0})
        check(True)
        routes['/v2/meta'] = (200, {'runningJobs': 0})
        routes['/v1/snapshot'] = (200, {'leases': [{}, {}]})
        check(False, ('2 session',))
        routes['/v1/tasks'] = (403, {})
        check(False, ('at least 2 session',))
        routes['/v1/snapshot'] = (404, {})
        check(False, ('session', 'unknown'))
        routes['/v2/meta'] = (200, {'liveSessions': 0})
        check(False, ('job', 'unknown'))
        routes['/v2/meta'] = (200, {'liveSessions': 0, 'runningJobs': 2})
        check(False, ('2', 'landing'))
        check(True, ('warning',), force=True)
        routes['/v2/meta'] = (200, {'liveSessions': 0, 'runningJobs': 0})
        pid_override = root / 'actions.pid'
        server.replace_after_meta = pid_override
        check(False, ('same local service',))
        server.replace_after_meta = None
        pid_override.unlink()
        sequence = root / 'actions.sequence'
        sequence.write_text(f'running:{os.getpid()}\nrunning:{os.getpid()}\nrunning:4294967295\n')
        check(False, ('same local service',))
        (root / 'actions.reads').unlink()
        sequence.write_text(f'stopped:0\nrunning:{os.getpid()}\n')
        log = root / 'actions'
        log.unlink(missing_ok=True)
        changed = subprocess.run([binary, 'daemon', 'restart'], env=env, capture_output=True, text=True, timeout=12)
        assert changed.returncode == 0, changed.stderr
        calls = log.read_text().splitlines() if log.exists() else []
        assert not any('-k' in c.split() or 'restart' in c.split() or 'bootout' in c.split() for c in calls), calls
        sequence.unlink()
        bare_url = env['VAPOR_DAEMON_URL']
        env['VAPOR_DAEMON_URL'] += '/proxy'
        requests.clear()
        check(False, ('verify',))
        assert not requests, requests
        env['VAPOR_DAEMON_URL'] = bare_url
        env['MANAGED_PID'] = '4294967295'
        requests.clear()
        routes['/v2/meta'] = (200, {'liveSessions': 0, 'runningJobs': 0})
        check(False, ('verify',))
        assert not requests, requests
        check(True, ('warning',), force=True)

        class IPv6Server(ThreadingHTTPServer):
            address_family = socket.AF_INET6

        alternate = [(socketserver.ThreadingUnixStreamServer(str(root / 'daemon.sock'), Host),
                      f'unix://{root}/daemon.sock')]
        if socket.has_ipv6:
            try:
                ipv6 = IPv6Server(('::1', 0), Host)
            except OSError as error:
                if error.errno not in (errno.EADDRNOTAVAIL, errno.EAFNOSUPPORT):
                    raise
            else:
                alternate.append((ipv6, f'http://[::1]:{ipv6.server_address[1]}'))
        for host, url in alternate:
            with host:
                host.replace_after_meta = None
                worker = threading.Thread(target=host.serve_forever, daemon=True)
                worker.start()
                try:
                    env['VAPOR_DAEMON_URL'] = url
                    env['MANAGED_PID'] = str(os.getpid())
                    check(True)
                    env['MANAGED_PID'] = '4294967295'
                    requests.clear()
                    check(False, ('verify',))
                    assert not requests, requests
                finally:
                    host.shutdown()
                    worker.join()
    finally:
        server.shutdown()
        thread.join()
print('Verified known and unknown activity, managed peer identity, service replacement, idempotent start and explicit recovery.')
