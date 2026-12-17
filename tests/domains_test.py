#!/usr/bin/env python3
"""Offline tests for one configuration file per domain and for programs writing the same file.
HOME is a temporary directory; credentials and providers are synthetic."""
import contextlib
import fcntl
import json
import os
from pathlib import Path
import pty
import shlex
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture_server import FixtureServer  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get('CMAIL_BIN', ROOT / 'target' / 'debug' / 'cmail'))
SETTER = ROOT / 'skills/cmail-setup/scripts/set_config.py'
OWNER = 'owner@example.net'


def config(domain, token):
    return f'DOMAIN={domain}\nDEST_EMAIL={OWNER}\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN={token}\n'


class Domains(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.default = self.home / '.config/cmail/.env'
        self.own = self.default.parent / 'domains/example.org.env'
        self.default.parent.mkdir(parents=True)
        self.private(self.default, config('example.com', 'token-com'))
        self.calls, self.auth, responses = (self.home / name for name in ('calls', 'auth', 'responses.json'))
        fixtures = {'/user/tokens/verify': {'success': True, 'result': {'status': 'active'}}}
        for domain, letter in (('example.com', 'a'), ('example.org', 'c')):
            fixtures.update(self.cloudflare(domain, letter * 32))
        responses.write_text(json.dumps(fixtures))
        server = FixtureServer(str(responses), str(self.calls), auth_log=str(self.auth))
        self.addCleanup(server.close)
        self.env = {'HOME': str(self.home), 'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8', 'CMAIL_CF_API': server.url}

    @staticmethod
    def private(path, text):
        path.parent.mkdir(mode=0o700, exist_ok=True)
        path.write_text(text)
        path.chmod(0o600)

    @staticmethod
    def cloudflare(domain, zone):
        account, rules = chr(ord(zone[0]) + 1) * 32, f'/zones/{zone}/email/routing/rules'
        rule = {'id': 'r1', 'enabled': True, 'matchers': [{'type': 'literal', 'field': 'to', 'value': 'hello@' + domain}],
                'actions': [{'type': 'forward', 'value': [OWNER]}]}
        ok = lambda result: {'success': True, 'result': result}
        return {
            '/zones?name=' + domain: ok([{'id': zone, 'name': domain}]),
            '/zones/' + zone: ok({'id': zone, 'name': domain, 'status': 'active', 'account': {'id': account},
                                  'name_servers': ['a.ns.cloudflare.com', 'b.ns.cloudflare.com']}),
            f'/zones/{zone}/email/routing': ok({'enabled': True, 'status': 'ready'}),
            rules + '?per_page=50&page=1': ok([rule]),
            rules + '/catch_all': ok(None),
            f'/accounts/{account}/email/routing/addresses?per_page=50&page=1': ok(
                [{'email': OWNER, 'verified': '2026-01-01T00:00:00Z'}]),
        }

    def start(self, *args, env=None, program=None, terminal=False):
        master, slave = pty.openpty() if terminal else (None, subprocess.DEVNULL)
        process = subprocess.Popen([*(program or [str(BIN)]), *map(str, args)], stdin=slave, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, text=True, env={**self.env, **(env or {})}, cwd=self.home)
        self.addCleanup(process.stdout.close)
        self.addCleanup(process.stderr.close)
        self.addCleanup(process.kill)
        if terminal:
            os.close(slave)
            self.addCleanup(os.close, master)
        return process

    def finish(self, process, code=0):
        out, err = process.communicate(timeout=20)
        self.assertEqual(process.returncode, code, out + err)
        return out, err

    def cmail(self, *args, code=0, **options):
        return self.finish(self.start(*args, **options), code)

    def tokens(self):
        """The distinct credentials sent since the last call."""
        used = {line.split()[-1] for line in self.auth.read_text().splitlines()} if self.auth.exists() else set()
        self.auth.unlink(missing_ok=True)
        return used

    @contextlib.contextmanager
    def lock(self, path):
        fd = os.open(path.parent, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            yield
        finally:
            os.close(fd)

    def assertMode(self, path, mode):
        self.assertEqual(oct(path.stat().st_mode & 0o777), oct(mode))

    def test_two_domains_work_side_by_side(self):
        self.private(self.own, config('example.org', 'token-org'))
        before = self.default.read_bytes()
        com, org = (FixtureServer.auth_hash('Bearer token-' + name) for name in ('com', 'org'))
        for args, domain, token in (((), 'example.com', com), (('--domain', 'example.org'), 'example.org', org),
                                    (('--domain', 'Example.ORG'), 'example.org', org),
                                    (('--domain', 'example.com'), 'example.com', com)):
            with self.subTest(args=args):
                out, _ = self.cmail('list', '--format', 'json', *args)
                self.assertEqual(json.loads(out)['data']['domain'], domain)
                self.assertEqual(self.tokens(), {token})
        out, _ = self.cmail('forward', 'hello', '--save', 'new@example.org', '--domain', 'example.org', terminal=True)
        self.assertIn("SAVED_INBOXES='hello@example.org:owner@example.net,new@example.org'\n", self.own.read_text())
        self.assertEqual(self.default.read_bytes(), before)
        self.assertEqual(self.tokens(), {org})
        # The suggested command goes to the same file.
        command = shlex.split(out.split('Switch with: ')[1])
        self.assertEqual(command, ['cmail', '--config', str(self.own), 'forward', 'hello@example.org', '--domain', 'example.org'])
        out, _ = self.cmail('setup', '--domain', 'example.org', '--addresses', 'hello', terminal=True)
        self.assertIn('hello@example.org -> owner@example.net', out)
        self.assertIn("CF_ZONE_ID='" + 'c' * 32 + "'\n", self.own.read_text())
        self.assertEqual(self.default.read_bytes(), before)
        for path in (self.default, self.own):
            self.assertMode(path, 0o600)

    def test_a_stopped_setup_names_the_domains_own_file(self):
        self.private(self.own, config('example.org', '').replace(OWNER, ''))
        _, err = self.cmail('setup', '--domain', 'example.org', '--dry-run', code=3)
        self.assertIn('DEST_EMAIL is required', err)
        self.assertIn(f"In the commands above, use: cmail --config '{self.own}'\n", err)
        _, err = self.cmail('setup', '--domain', 'example.net', '--dry-run', code=1)
        self.assertNotIn('--config', err)

    def test_an_existing_env_needs_no_migration(self):
        before = self.default.read_bytes()
        out, _ = self.cmail('config', 'path')
        self.assertEqual(out, f'{self.default}\n')
        self.assertIn('hello@example.com', self.cmail('list')[0])
        # Without a file of its own, another domain still uses the default file and its token.
        self.assertIn('hello@example.org', self.cmail('list', '--domain', 'example.org')[0])
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-com')})
        self.assertEqual(self.default.read_bytes(), before)
        self.assertEqual(sorted(p.name for p in self.default.parent.iterdir()), ['.env'])
        # The default file stays in use for its domain, even next to a file in domains/.
        self.private(self.own.with_name('example.com.env'), config('example.com', 'token-unused'))
        self.cmail('list', '--domain', 'example.com')
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-com')})

    def test_a_chosen_file_goes_before_the_domains_own_file(self):
        self.private(self.own, config('example.org', 'token-org'))
        chosen = self.home / 'chosen.env'
        self.private(chosen, config('example.com', 'token-chosen'))
        for args, env in ((('--config', chosen), {}), ((), {'CMAIL_CONFIG': str(chosen)}), ((), {'ENV_FILE': str(chosen)})):
            with self.subTest(args=args, env=env):
                self.cmail('list', '--domain', 'example.org', *args, env=env)
                self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-chosen')})

    def test_files_are_private(self):
        self.cmail('config', 'init', '--config', self.own)
        self.assertMode(self.own.parent, 0o700)
        self.assertMode(self.own, 0o600)
        self.cmail('config', 'set', 'DOMAIN', 'example.org', '--config', self.own)
        self.assertMode(self.own, 0o600)
        self.assertEqual([p.name for p in self.own.parent.iterdir()], [self.own.name])
        # A domain's file has the same safety checks as the default one.
        self.own.chmod(0o644)
        _, err = self.cmail('list', '--domain', 'example.org', code=3)
        self.assertIn('selected config must have mode 600', err)

    def test_programs_that_write_at_the_same_time_lose_no_change(self):
        key = 'SAVED_INBOXES'
        with self.lock(self.default):
            waiting = [
                self.start('forward', 'hello', '--save', 'one@example.org', terminal=True),
                self.start('forward', 'hello', '--save', 'two@example.org', terminal=True),
                self.start('config', 'set', 'NOTIFY_FROM', 'alerts'),
                self.start(self.default, 'CF_ACCOUNT_ID=' + 'e' * 32, program=[sys.executable, str(SETTER)]),
            ]
            # Both forwards have made their last request when the inboxes were read twice.
            deadline = time.monotonic() + 15
            while not self.calls.exists() or self.calls.read_text().count('/email/routing/addresses') < 2:
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.01)
            time.sleep(0.5)
            self.assertEqual([process.poll() for process in waiting], [None] * 4)
            self.assertEqual(self.default.read_text(), config('example.com', 'token-com'))
            # This test is the fifth program: what it saves before it lets go must survive too.
            self.private(self.default, config('example.com', 'token-com') + f"{key}='hello@example.com:zero@example.org'\n")
        for process in waiting:
            self.finish(process)
        text = self.default.read_text()
        saved = next(line for line in text.splitlines() if line.startswith(key + '='))
        self.assertEqual(sorted(saved.split(':')[1].strip("'").split(',')),
                         sorted([OWNER, 'zero@example.org', 'one@example.org', 'two@example.org']))
        self.assertIn("NOTIFY_FROM='alerts'\n", text)
        self.assertIn("CF_ACCOUNT_ID='" + 'e' * 32 + "'\n", text)
        self.assertMode(self.default, 0o600)
        self.assertEqual(sorted(p.name for p in self.default.parent.iterdir()), ['.env'])

    def test_a_lock_that_is_never_released_saves_nothing(self):
        before = self.default.read_bytes()
        with self.lock(self.default):
            waiting = [self.start('config', 'set', 'NOTIFY_FROM', 'alerts'),
                       self.start(self.default, 'NOTIFY_FROM=alerts', program=[sys.executable, str(SETTER)])]
            errors = [self.finish(process, code=1)[1] for process in waiting]
        self.assertIn(f'another program keeps {self.default} locked — close it or try again later; nothing was saved', errors[0])
        self.assertIn('another program keeps the selected config locked', errors[1])
        self.assertEqual(self.default.read_bytes(), before)

    def test_setup_keeps_a_token_saved_while_it_runs(self):
        # The lock stops setup at its first write, the zone ID: step 3 has checked the old token by then.
        process = self.start('setup', terminal=True)
        with self.lock(self.default):
            deadline = time.monotonic() + 15
            while not self.calls.exists() or '/zones/' not in self.calls.read_text():
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.01)
            self.private(self.default, config('example.com', 'token-new'))
        self.finish(process)
        self.assertIn('CLOUDFLARE_API_TOKEN=token-new\n', self.default.read_text())
        # A token from the environment is still saved, as before.
        self.cmail('setup', env={'CLOUDFLARE_API_TOKEN': 'token-env'}, terminal=True)
        self.assertIn("CLOUDFLARE_API_TOKEN='token-env'\n", self.default.read_text())

    def test_setup_does_not_claim_to_create_a_file_it_cannot(self):
        (self.home / 'file').write_text('')
        (self.home / 'broken').symlink_to(self.home / 'nowhere')
        for parent in ('file', 'broken'):
            with self.subTest(parent=parent):
                path = self.home / parent / 'c.env'
                _, err = self.cmail('setup', '--config', path, code=1, terminal=True)
                self.assertIn(f'could not create config at {path} — check the parent directory is writable', err)
                self.assertNotIn(f'created {path}', err)

    def test_many_writes_at_once_all_survive(self):
        values = {'DEST_EMAIL': 'x@example.net', 'ADDRESSES': 'a,b', 'NOTIFY_FROM': 'alerts', 'GDDY_ENV': 'ote',
                  'CF_ACCOUNT_ID': 'd' * 32, 'CF_ZONE_ID': 'f' * 32, 'REGISTRAR': 'manual', 'DRY_RUN': '1'}
        for _ in range(5):
            self.private(self.default, config('example.com', 'token-com'))
            for process in [self.start('config', 'set', key, value) for key, value in values.items()]:
                self.finish(process)
            text = self.default.read_text()
            for key, value in values.items():
                self.assertIn(f"{key}='{value}'\n", text)
            self.assertIn('CLOUDFLARE_API_TOKEN=token-com\n', text)

    def test_a_new_domain_that_cannot_be_saved_names_the_zone_id(self):
        # The zone ID a new DOMAIN clears was saved first, so errors name it, as they did before locking.
        self.default.unlink()
        _, err = self.cmail('config', 'set', 'DOMAIN', 'example.org', code=3)
        self.assertIn('cmail: could not save CF_ZONE_ID; check file permissions\n', err)
        self.private(self.default, config('example.com', 'token-com'))
        before = self.default.read_bytes()
        self.default.parent.chmod(0o500)
        self.addCleanup(self.default.parent.chmod, 0o700)
        advice = ' in config — check file/directory permissions and disk space, then re-run cmail setup; do not share secret values\n'
        for args, named, options in ((('config', 'set', 'DOMAIN', 'example.org'), 'CF_ZONE_ID', {}),
                                     (('config', 'set', 'DOMAIN', 'example.com'), 'DOMAIN', {}),
                                     (('setup', '--domain', 'example.org'), 'DOMAIN', {'terminal': True})):
            with self.subTest(args=args):
                _, err = self.cmail(*args, code=1, **options)
                self.assertIn(f'error: could not save {named}{advice}', err)
        self.assertEqual(self.default.read_bytes(), before)


if __name__ == '__main__':
    unittest.main()
