# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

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

# HTTPServer looks up its own name, which takes 35 seconds on some Macs.
socket.getfqdn = lambda name: name
binary = pathlib.Path(sys.argv[1]).resolve(strict=True)
requests = []
routes = {}


class Host(BaseHTTPRequestHandler):
    def do_GET(self):
        requests.append(self.path)
        if self.path == '/v2/meta' and self.server.after_meta is not None:
            self.server.after_meta()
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
    server.after_meta = None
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
      sed -n "${n##* }p" "$RESTART_LOG.sequence" > "$RESTART_LOG.row"
      IFS=: read -r MANAGED_STATE MANAGED_PID MANAGED_EXECS < "$RESTART_LOG.row"
    fi;;
esac
case "$*" in
  *print*)
    case "$MANAGED_STATE" in
      unloaded) echo 'Could not find service "town.vapor.vapord" in domain for user gui' >&2; exit 113;;
      stopped) echo 'synthetic = {'; echo '  state = not running'; echo '}';;
      *) echo 'synthetic = {'; echo "  state = running"; echo "  pid = $MANAGED_PID"
        if [ -f "$RESTART_LOG.execs" ]; then MANAGED_EXECS=$(wc -l < "$RESTART_LOG.execs"); fi
        if [ -n "$MANAGED_EXECS" ]; then echo "  execs = $MANAGED_EXECS"; fi
        echo '}';;
    esac;;
  *show*) echo LoadState=loaded
    if [ "$MANAGED_STATE" = stopped ]; then echo ActiveState=inactive; echo MainPID=0
    else echo ActiveState=active; echo "MainPID=$MANAGED_PID"; fi;;
  *bootout*|*' stop '*)
    if [ -e "$SERVICE_FILE" ]; then echo "$*" >> "$RESTART_LOG"; else echo "$* without its file" >> "$RESTART_LOG"; fi
    if [ -f "$RESTART_LOG.canceled" ]; then rm "$RESTART_LOG.canceled"; exit 1; fi;;
  *restart*|*kickstart*|*start*|*bootstrap*) echo "$*" >> "$RESTART_LOG";;
  *kill*) echo "$*" >> "$RESTART_LOG"
    if [ -f "$RESTART_LOG.deaf" ]; then exit 1; fi
    echo 'another program' >> "$RESTART_LOG.execs";;
  *) exit 1;;
esac
""")
        stub.chmod(0o700)
    mac = sys.platform == 'darwin'
    service_file = root / ('Library/LaunchAgents/town.vapor.vapord.plist' if mac else '.config/systemd/user/vapord.service')
    service_file.parent.mkdir(parents=True)
    env = dict(PATH=str(root) + os.pathsep + '/usr/bin:/bin', HOME=temp, SERVICE_FILE=str(service_file),
               VAPOR_DAEMON_URL=f'http://127.0.0.1:{server.server_port}',
               MANAGED_PID=str(os.getpid()), RESTART_LOG=str(root / 'actions'))
    routes['/v1/health'] = (200, {'status': 'ok', 'version': '0.7.10'})

    def end(verb, path=env['PATH'], stuck=False):
        """`stop` or `uninstall`, and how the service manager was asked to end the service."""
        if stuck:
            service_file.mkdir()
        else:
            service_file.write_text('<plist><dict/></plist>' if mac else '[Service]\n')
        (root / 'actions').write_text('')
        proc = subprocess.run([binary, 'daemon', verb], env={**env, 'PATH': path}, capture_output=True, text=True, timeout=12)
        assert service_file.exists() == (stuck or verb == 'stop'), proc.stderr
        if stuck:
            service_file.rmdir()
        return proc, (root / 'actions').read_text().splitlines()

    def check(allow, words=(), force=False):
        (root / 'actions').unlink(missing_ok=True)
        cmd = [binary, 'daemon', 'restart'] + (['--force'] if force else [])
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=12)
        assert (root / 'actions').exists() == allow, (allow, proc.stderr)
        assert (proc.returncode == 0) == allow, (proc.returncode, proc.stderr)
        assert all(word in proc.stderr.lower() for word in words), proc.stderr
        return (root / 'actions').read_text().splitlines() if allow else []

    try:
        if mac:
            service_file.write_text('<plist><dict/></plist>')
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
        # The service ends a while after `bootout` returns, and an open screen can start it once more in that time. With
        # systemd that cancels the stop. A start right after these two has to find nothing that still runs. The service
        # ends also when its file can't be removed.
        ending = f'bootout gui/{os.getuid()}/town.vapor.vapord' if mac else '--user stop vapord.service'
        commands = (('stop', False, ending), ('uninstall', False, f'{ending} without its file'), ('uninstall', True, ending))
        for verb, stuck, asked in commands:
            for seen in ([7, 7, 7], [7, 7, 8, 8]) if mac else ([7], [7, 8]):
                sequence, reads = root / 'actions.sequence', root / 'actions.reads'
                if mac:
                    sequence.write_text(''.join(f'running:{pid}\n' for pid in seen) + 'unloaded:0\n')
                    reads.write_text('')
                elif len(seen) == 2:
                    (root / 'actions.canceled').touch()
                ended, calls = end(verb, stuck=stuck)
                assert (ended.returncode != 0) == ('failed to remove' in ended.stderr) == stuck, ended.stderr
                assert calls == [asked] * len(set(seen)), (verb, seen, calls)
                if mac:
                    looks = len(reads.read_text().splitlines())
                    assert looks == len(seen) + 1, (verb, seen, looks)
                    sequence.unlink()
                    reads.unlink()
        # Without the service manager it still removes the file. Some Linux computers have none for a person. A Mac always
        # has one, so there it fails.
        alone, _ = end('uninstall', '/usr/bin' if mac else str(root / 'nothing'))
        assert (alone.returncode != 0) == ('launchctl' in alone.stderr) == mac, alone.stderr
        if mac:
            service_file.write_text('<plist><dict/></plist>')
        # A daemon from before 0.7.11 can't say whether it has jobs of its own.
        check(False, ('job', 'unknown'))
        routes['/v2/meta'] = (200, {'liveSessions': 2})
        check(False, ('job', 'unknown'))
        # Sessions go on without the daemon, so they don't hold it up. This is what 0.7.85 says.
        routes['/v2/meta'] = (200, {
            'host': 'mac', 'features': [{'name': 'events', 'levels': []}],
            'log': {'id': '0a' * 16, 'head': 9, 'lost': 0}, 'event_types': [], 'open_families': [],
            'reserved_prefixes': [], 'v1_aliases': {}, 'version': '0.7.85',
            'daemonProtocol': {'min': 1, 'max': 1}, 'updatePending': {'version': '0.8.0'},
            'liveSessions': 2, 'runningJobs': 0})
        check(True)
        routes['/v2/meta'] = (200, {'liveSessions': 0, 'runningJobs': 2})
        check(False, ('2 job',))
        check(True, ('warning',), force=True)
        # [screen.restart] launchd refuses the first start of another release and tries again ten seconds later. It isn't
        # asked for one when the daemon says that it can start its next release itself, and when launchd counts the
        # programs that have run in the process. Otherwise nobody could tell whether it did.
        service = f'gui/{os.getuid()}/town.vapor.vapord'
        again, itself = f'kickstart -k {service}', f'kill SIGUSR2 {service}'
        execs, deaf = root / 'actions.execs', root / 'actions.deaf'
        able = {'liveSessions': 2, 'features': [{'name': 'restart-in-place', 'levels': []}]}
        for says, counts, hears, calls in [
                (able, True, True, [itself]),
                (able, True, False, [itself, again]),
                (able, False, True, [again]),
                ({'liveSessions': 2}, True, True, [again])]:
            for jobs in (0, 1):
                execs.unlink(missing_ok=True)
                deaf.unlink(missing_ok=True)
                if counts:
                    execs.write_text('the first program\n')
                if not hears:
                    deaf.touch()
                routes['/v2/meta'] = (200, {**says, 'runningJobs': jobs})
                if jobs:
                    check(False, ('1 job',))
                asked = check(True, ('warning',) if jobs else (), force=bool(jobs))
                assert asked == (calls if mac else ['--user restart vapord.service']), (says, counts, hears, jobs, asked)
        execs.unlink(missing_ok=True)
        # Between the answer and the signal, the process can have started another program, and the signal would end one that
        # doesn't know it. With `--force` the service starts again whatever it runs by then.
        me, sequence, reads = os.getpid(), root / 'actions.sequence', root / 'actions.reads'
        if mac:
            routes['/v2/meta'] = (200, {**able, 'runningJobs': 0})
            execs.write_text('the first program\n')
            server.after_meta = lambda: execs.write_text('the first program\nanother program\n')
            check(False, ('same local service',))
            server.after_meta = None
            execs.unlink()
            sequence.write_text(f'running:{me}:1\nrunning:{me}:1\nrunning:{me}:2\n')
            check(False, ('same local service',))
            reads.unlink()
        routes['/v2/meta'] = (200, {**able, 'runningJobs': 1})
        sequence.write_text(f'running:{me}:1\nrunning:{me}:1\nrunning:4294967295:1\n')
        asked = check(True, ('warning',), force=True)
        assert asked == ([again] if mac else ['--user restart vapord.service']), asked
        sequence.unlink()
        reads.unlink()
        routes['/v2/meta'] = (200, {'liveSessions': 0, 'runningJobs': 0})
        pid_override = root / 'actions.pid'
        server.after_meta = lambda: pid_override.write_text('4294967295\n')
        check(False, ('same local service',))
        server.after_meta = None
        pid_override.unlink()
        sequence.write_text(f'running:{me}\nrunning:{me}\nrunning:4294967295\n')
        check(False, ('same local service',))
        reads.unlink()
        sequence.write_text(f'stopped:0\nrunning:{me}\n')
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
                host.after_meta = None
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
print('Verified known and unknown activity, managed peer identity, service replacement, a restart in place, idempotent start, '
      'a stop that waits, and explicit recovery.')
