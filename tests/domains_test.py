#!/usr/bin/env python3
"""Offline tests for one configuration file per domain and for programs writing the same file.
HOME is a temporary directory; credentials and providers are synthetic."""
import contextlib
import fcntl
import json
import os
from pathlib import Path
import pty
import re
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
        self.fixtures, self.responses = fixtures, responses
        server = FixtureServer(str(responses), str(self.calls), auth_log=str(self.auth))
        self.addCleanup(server.close)
        # Public DNS is a fixture too: no _dmarc record, for any domain.
        dns = self.home / 'dns.json'
        dns.write_text(json.dumps({f'/dns-query?name=_dmarc.{d}&type=TXT': {'Status': 3} for d in ('example.com', 'example.org')}))
        doh = FixtureServer(str(dns), str(self.home / 'dns-calls'), prefix='')
        self.addCleanup(doh.close)
        self.env = {'HOME': str(self.home), 'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8', 'CMAIL_CF_API': server.url,
                    'CMAIL_DOH_URL': doh.url + '/dns-query', 'BROWSER': 'true'}  # which opens nothing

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
        advice = ' in config — check file/directory permissions and disk space, then re-run {} setup; do not share secret values\n'
        # Setup of another domain than the file's names both; config set is for the default file as it is.
        chosen = f"cmail --config '{self.default}' --domain example.org"
        for args, named, cmail, options in (
                (('config', 'set', 'DOMAIN', 'example.org'), 'CF_ZONE_ID', 'cmail', {}),
                (('config', 'set', 'DOMAIN', 'example.com'), 'DOMAIN', 'cmail', {}),
                (('setup', '--domain', 'example.org', '--config', self.default), 'DOMAIN', chosen, {'terminal': True})):
            with self.subTest(args=args):
                _, err = self.cmail(*args, code=1, **options)
                self.assertIn(f'error: could not save {named}{advice.format(cmail)}', err)
        self.assertEqual(self.default.read_bytes(), before)

    def domains(self, *args, code=0, **options):
        out, err = self.cmail('domains', *args, '--format', 'json', code=code, **options)
        if code:
            self.assertEqual(out, '')
            return err
        result = json.loads(out)
        self.assertEqual((result['schema_version'], result['command']), (1, 'domains ' + args[0]))
        return result['data']

    def files(self):
        return {str(p.relative_to(self.home)): p.read_bytes() for p in self.home.rglob('*env*') if p.is_file()}

    def test_domains_list_shows_every_file_and_its_state(self):
        directory = self.own.parent
        self.private(self.own, config('example.org', 'token-org'))
        self.private(directory / 'empty.example.env', config('empty.example', ''))
        self.private(directory / 'example.com.env', config('example.com', 'token-unused'))
        self.private(directory / 'moved.example.env', config('other.example', 'token-x'))
        self.private(directory / 'open.example.env', config('open.example', 'token-x'))
        (directory / 'open.example.env').chmod(0o644)
        (directory / 'link.example.env').symlink_to(self.own)
        for name in ('.cmail-config.1a', 'notes.txt', 'not a domain.env', '.env'):
            self.private(directory / name, 'leftover')
        # Exported settings are not what the files say.
        rows = self.domains('list', env={'CLOUDFLARE_API_TOKEN': 'token-env', 'DOMAIN': 'env.example'})['domains']
        self.assertEqual([(row['domain'], row['state'], row['default']) for row in rows], [
            ('example.com', 'ready', True), ('empty.example', 'incomplete', False), ('example.com', 'unused', False),
            ('example.org', 'ready', False), ('link.example', 'invalid', False), ('moved.example', 'invalid', False),
            ('open.example', 'invalid', False)])
        self.assertEqual([row['path'] for row in rows[:2]], [str(self.default), str(directory / 'empty.example.env')])
        messages = {Path(row['path']).name: row['message'] for row in rows}
        self.assertEqual((messages['.env'], messages['empty.example.env']), ('', 'CLOUDFLARE_API_TOKEN is required'))
        self.assertIn('other.example', messages['moved.example.env'])
        self.assertIn('mode 600', messages['open.example.env'])
        self.assertIn('not a symlink', messages['link.example.env'])
        out, _ = self.cmail('domains', 'list')
        self.assertEqual(out.splitlines()[0], f'example.com\tready\tdefault\t{self.default}\t')
        self.assertEqual(len(out.splitlines()), 7)
        self.assertNotIn('token-', out + json.dumps(rows))
        self.assertFalse(self.calls.exists())

    def test_domains_list_without_any_file(self):
        self.default.unlink()
        self.assertEqual(self.domains('list'), {'domains': []})
        self.assertEqual(self.cmail('domains', 'list'), ('', ''))
        self.private(self.default, '')
        self.assertEqual(self.domains('list')['domains'][0]['domain'], None)

    def test_domains_add_creates_a_file_the_other_commands_use(self):
        before = self.default.read_bytes()
        data = self.domains('add', 'Example.ORG')
        self.assertEqual(data, {'domain': 'example.org', 'path': str(self.own), 'created': True})
        self.assertMode(self.own, 0o600)
        self.assertMode(self.own.parent, 0o700)
        text = self.own.read_text()
        self.assertIn("DOMAIN='example.org'\n", text)
        self.assertIn('# Cloudflare API token.', text)
        self.assertEqual(self.domains('list')['domains'][1]['state'], 'incomplete')
        # Adding it again keeps what was saved in the meantime.
        self.private(self.own, config('example.org', 'token-org'))
        self.assertFalse(self.domains('add', 'example.org')['created'])
        self.assertEqual(self.own.read_text(), config('example.org', 'token-org'))
        self.cmail('list', '--domain', 'example.org')
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-org')})
        # The default file already serves its domain, so a second file would never be used.
        self.assertEqual(self.domains('add', 'example.com'), {'domain': 'example.com', 'path': str(self.default), 'created': False})
        self.assertEqual([p.name for p in self.own.parent.iterdir()], [self.own.name])
        self.assertEqual(self.default.read_bytes(), before)
        out, _ = self.cmail('domains', 'add', 'example.net')
        self.assertTrue(out.endswith('/domains/example.net.env\nNext: cmail setup --domain example.net\n'), out)
        for bad in ('../evil.com', 'example', 'a/b.com', '.env'):
            self.assertIn('DOMAIN must be a domain name', self.domains('add', bad, code=2))

    def test_domains_import_copies_a_file_that_is_not_private(self):
        source = self.home / '.env-example.org'
        text = '# my notes\n' + config('Example.org', 'token-org')
        for mode in (0o644, 0o400, 0o600):
            with self.subTest(mode=oct(mode)):
                source.unlink(missing_ok=True)
                self.own.unlink(missing_ok=True)
                self.private(source, text)
                source.chmod(mode)
                out, err = self.cmail('domains', 'import', '.env-example.org', '--format', 'json')
                self.assertEqual(json.loads(out)['data'], {'imported': [
                    {'domain': 'example.org', 'path': str(self.own), 'source': '.env-example.org'}]})
                self.assertEqual('other users may be able to read' in err, mode == 0o644, err)
                self.assertNotIn('token-org', out + err)
                self.assertEqual(self.own.read_text(), text)
                self.assertMode(self.own, 0o600)
                self.assertEqual(source.read_text(), text)
                self.assertMode(source, mode)
        self.assertFalse(self.calls.exists())
        self.cmail('list', '--domain', 'example.org')
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-org')})

    def test_domains_import_takes_all_files_or_none(self):
        good, other = self.home / '.env-example.org', self.home / '.env-example.net'
        self.private(good, config('example.org', 'token-org'))
        self.private(other, config('example.net', 'token-net'))
        (self.home / 'link').symlink_to(other)
        bad = {'no-domain': ('DEST_EMAIL=a@example.net\n', 3, 'DOMAIN is required'),
               'syntax': ('DOMAIN=$(id)\n', 3, 'expansions/commands are not allowed'),
               'value': ('DOMAIN=example.net\nDEST_EMAIL=secret-value\n', 3, 'DEST_EMAIL has an invalid value'),
               'default': (config('example.com', 'token-x'), 1, f'example.com is already configured in {self.default}'),
               'twice': (config('EXAMPLE.org', 'token-x'), 1, '.env-example.org is for example.org too'),
               'crlf': ('DOMAIN=example.net\r\n', 3, 'line 1: Windows line endings (CRLF); save the file with LF line endings'),
               'link': (None, 3, 'not a symlink'), 'missing': (None, 3, 'must be a readable')}
        for name, (text, code, message) in bad.items():
            with self.subTest(name=name):
                if text is not None:
                    self.private(self.home / name, text)
                err = self.domains('import', '.env-example.org', name, code=code)
                self.assertIn(f'nothing was imported — {name}: ', err)
                self.assertIn(message, err)
                self.assertNotIn('secret-value', err)
                self.assertFalse(self.own.parent.exists())
        self.assertIn('missing: the file does not exist; it must be', self.domains('import', 'missing', code=3))
        self.assertIn('hint: cmail domains import --help\n', self.domains('import', 'value', code=3))
        self.assertEqual([row['domain'] for row in self.domains('import', good, other)['imported']], ['example.org', 'example.net'])
        # An existing file is never replaced.
        self.private(self.own, config('example.org', 'token-new'))
        before = self.files()
        self.assertIn(f'already configured in {self.own}', self.domains('import', good, code=1))
        self.assertEqual(self.files(), before)

    def test_domains_add_and_import_report_a_default_file_they_cannot_read(self):
        # It may be for the same domain, and then the new file would never be used.
        self.private(self.home / '.env-example.org', config('example.org', 'token-org'))
        self.default.chmod(0o644)
        for args in (('add', 'example.com'), ('add', 'example.org'), ('import', '.env-example.org')):
            with self.subTest(args=args):
                self.assertIn(f'{self.default}: selected config must have mode 600', self.domains(*args, code=3))
                self.assertFalse(self.own.parent.exists())

    def test_domains_remove_deletes_only_the_local_file(self):
        self.private(self.own, config('example.org', 'token-org'))
        self.private(self.own.with_name('example.net.env'), config('example.net', 'token-net'))
        before = self.files()
        # Without a terminal nothing can be asked, so nothing is deleted.
        self.assertIn('add --yes', self.domains('remove', 'example.org', code=2))
        self.assertEqual(self.files(), before)
        self.assertEqual(self.domains('remove', 'Example.org', '--yes'),
                         {'domain': 'example.org', 'path': str(self.own), 'removed': True})
        del before[str(self.own.relative_to(self.home))]
        self.assertEqual(self.files(), before)
        self.assertIn('example.org has no configuration file', self.domains('remove', 'example.org', '--yes', code=2))
        self.assertIn('default file, which was not deleted', self.domains('remove', 'example.com', '--yes', code=1))
        self.assertIn('DOMAIN must be a domain name', self.domains('remove', '../.env', '--yes', code=2))
        self.assertEqual(self.files(), before)
        # A file cmail refuses to read can still be removed; a symlink goes, not its target.
        target = self.home / 'target.env'
        self.private(target, 'x')
        self.own.symlink_to(target)
        self.cmail('domains', 'remove', 'example.org', '--yes')
        self.assertFalse(self.own.is_symlink())
        self.assertEqual(target.read_text(), 'x')
        self.assertFalse(self.calls.exists())

    def test_domains_remove_asks_at_a_terminal(self):
        for answer, code in (('n', 1), ('', 1), ('y', 0)):
            with self.subTest(answer=answer):
                self.private(self.own, config('example.org', 'token-org'))
                master, slave = pty.openpty()
                self.addCleanup(os.close, master)
                os.write(master, (answer + '\n').encode())
                result = subprocess.run([str(BIN), 'domains', 'remove', 'example.org'], stdin=slave, capture_output=True,
                                        text=True, env=self.env, cwd=self.home, timeout=20)
                os.close(slave)
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertIn(f'Delete {self.own} with its settings and tokens?', result.stderr)
                self.assertEqual(self.own.exists(), code != 0)
        self.assertFalse(self.calls.exists())

    def test_domains_remove_waits_for_another_program(self):
        self.private(self.own, config('example.org', 'token-org'))
        with self.lock(self.own):
            process = self.start('domains', 'remove', 'example.org', '--yes')
            time.sleep(0.3)
            self.assertIsNone(process.poll())
            self.assertTrue(self.own.exists())
        self.finish(process)
        self.assertFalse(self.own.exists())

    def test_domains_and_a_chosen_file(self):
        chosen = self.home / 'chosen.env'
        self.private(chosen, config('example.net', 'token-chosen'))
        self.assertIn('not on --config', self.domains('list', '--config', chosen, code=2))
        out, err = self.cmail('domains', 'add', 'example.org', env={'CMAIL_CONFIG': str(chosen)})
        self.assertIn('CMAIL_CONFIG is set', err)
        self.assertIn(f"Next: cmail --config '{self.own}' setup\n", out)
        self.assertEqual(chosen.read_text(), config('example.net', 'token-chosen'))

    def test_domains_add_names_the_domain_while_another_is_exported(self):
        chosen = self.home / 'chosen.env'
        self.private(chosen, config('example.net', 'token-chosen'))
        for choose in ({}, {'CMAIL_CONFIG': str(chosen)}, {'ENV_FILE': str(chosen)}):
            for domain in ({}, {'DOMAIN': 'example.org'}, {'DOMAIN': 'example.com'}):
                env = {**choose, **domain}
                with self.subTest(env=env):
                    out, _ = self.cmail('domains', 'add', 'Example.org', env=env)
                    command = f"cmail --config '{self.own}' setup" if choose else 'cmail setup --domain example.org'
                    if choose and domain == {'DOMAIN': 'example.com'}:
                        command = f"cmail --config '{self.own}' --domain example.org setup"
                    self.assertEqual(out, f'Created private configuration: {self.own}\nNext: {command}\n')
                    with self.changes_only(self.own):
                        out, _ = self.shell(command, out, text=OWNER + '\nhello\ntoken-org\n', env=env)
                    self.assertIn('hello@example.org -> ', out)
                    self.assertIn("CF_ZONE_ID='" + 'c' * 32, self.own.read_text())
                    self.own.unlink()

    @unittest.skipIf(os.geteuid() == 0, 'permission bits do not apply to root')
    def test_domains_list_with_a_directory_it_cannot_read_fails(self):
        directory = self.own.parent
        self.private(self.own, config('example.org', 'token-org'))
        directory.chmod(0o000)
        self.addCleanup(directory.chmod, 0o700)
        message = f'could not read {directory} — check the directory permissions'
        self.assertIn(message, self.domains('list', code=1))
        out, err = self.cmail('domains', 'list', code=1)
        self.assertEqual(out, '')
        self.assertIn(message, err)
        self.assertNotIn('token-', err)

    def test_domains_list_and_import_warn_about_a_chosen_file(self):
        chosen = self.home / 'chosen.env'
        self.private(chosen, config('example.net', 'token-chosen'))
        source = self.home / '.env-example.org'
        self.private(source, config('example.org', 'token-org'))
        for name in ('CMAIL_CONFIG', 'ENV_FILE'):
            warning = f'{name} is set, so other commands use the file it names instead of these'
            with self.subTest(name=name, command='list'):
                out, err = self.cmail('domains', 'list', env={name: str(chosen)})
                self.assertEqual(out.splitlines()[0], f'example.com\tready\tdefault\t{self.default}\t')
                self.assertIn(warning, err)
            with self.subTest(name=name, command='import'):
                self.own.unlink(missing_ok=True)
                out, err = self.cmail('domains', 'import', source, '--format', 'json', env={name: str(chosen)})
                self.assertEqual(json.loads(out)['data']['imported'][0]['path'], str(self.own))
                self.assertIn(warning, err)
        # Both set: the warning names the one commands use.
        _, err = self.cmail('domains', 'list', env={'CMAIL_CONFIG': str(chosen), 'ENV_FILE': str(chosen)})
        self.assertIn('CMAIL_CONFIG is set', err)
        self.assertNotIn('ENV_FILE is set', err)
        # remove deletes the domain's own file whatever is chosen, so it does not warn.
        _, err = self.cmail('domains', 'remove', 'example.org', '--yes', env={'CMAIL_CONFIG': str(chosen)})
        self.assertNotIn('is set', err)
        self.assertFalse(self.own.exists())
        self.assertEqual(chosen.read_text(), config('example.net', 'token-chosen'))

    @unittest.skipIf(os.geteuid() == 0, 'permission bits do not apply to root')
    def test_domains_remove_that_cannot_delete_the_file_fails(self):
        self.private(self.own, config('example.org', 'token-org'))
        before = self.files()
        # The directory can still be opened and locked, but nothing in it can be deleted.
        self.own.parent.chmod(0o500)
        self.addCleanup(self.own.parent.chmod, 0o700)
        message = f'could not delete {self.own} — check that it still exists and the directory permissions'
        self.assertIn(message, self.domains('remove', 'example.org', '--yes', code=1))
        out, err = self.cmail('domains', 'remove', 'example.org', '--yes', code=1)
        self.assertEqual(out, '')
        self.assertIn(message, err)
        self.assertEqual(self.files(), before)
        self.assertFalse(self.calls.exists())

    def test_domains_help(self):
        out, _ = self.cmail('domains')
        self.assertEqual(out, self.cmail('domains', '-h')[0])
        for name in ('list', 'add', 'import', 'remove', 'default'):
            self.assertIn('\n  ' + name, out)
            self.assertIn('Usage: cmail domains ' + name, self.cmail('domains', name, '--help')[0])

    def typed(self, *args, text='\n', code=0, env=None):
        """Run at a terminal where `text` was typed already."""
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        os.write(master, text.encode())
        result = subprocess.run([str(BIN), *map(str, args)], stdin=slave, capture_output=True, text=True,
                                env={**self.env, **(env or {})}, cwd=self.home, timeout=20)
        os.close(slave)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        return result.stdout, result.stderr

    ORG = config('example.org', 'token-org').replace(OWNER, 'org@example.net') + 'CF_SENDING_TOKEN=send-org\n'

    def test_every_command_takes_the_domain(self):
        self.private(self.own, self.ORG)
        before = self.files()
        tokens = {FixtureServer.auth_hash('Bearer ' + name) for name in ('token-org', 'send-org')}
        # An exported DOMAIN does not go before the option.
        env = {'DOMAIN': 'example.com'}
        run = lambda *args, **options: self.cmail(*args, '--domain', 'Example.ORG', env=env, **options)
        data = lambda *args: json.loads(run(*args, '--format', 'json')[0])['data']
        self.assertEqual(data('status')['zone']['name'], 'example.org')
        self.assertEqual(data('list')['domain'], 'example.org')
        self.assertEqual(data()['domain'], 'example.org')
        self.assertEqual(data('setup', '--dry-run')['domain'], 'example.org')
        self.assertEqual(data('sending', 'enable', '--dry-run')['domain'], 'example.org')
        self.assertEqual({check['state'] for check in data('doctor')['checks']}, {'pass'})
        self.assertEqual(data('config', 'check')['checks'][0]['state'], 'pass')
        shown = data('config', 'show')
        self.assertEqual((shown['path'], shown['settings']['DOMAIN'], shown['settings']['DEST_EMAIL']),
                         (str(self.own), 'example.org', 'org@example.net'))
        self.assertEqual(run('config', 'path')[0], f'{self.own}\n')
        self.cmail('--domain', 'example.org', 'status')
        self.assertLessEqual(self.tokens(), tokens)
        # The fixture has no sending API, so notify fails after it chose the domain and its tokens.
        run('notify', 'done', '--to', OWNER, code=1)
        self.assertLessEqual(self.tokens(), tokens)
        self.assertIn('/zones?name=example.org', self.calls.read_text())
        self.assertNotIn('a' * 32, self.calls.read_text())
        out, _ = self.typed('send-as', '--domain', 'example.org', env=env)
        self.assertIn('hello@example.org', out)
        self.assertIn('org@example.net', out)
        self.assertEqual(self.files(), before)

    def answer(self, **fixtures):
        """Add Cloudflare answers, keyed by path (or 'METHOD path' for a write)."""
        self.fixtures.update(fixtures)
        self.responses.write_text(json.dumps(self.fixtures))

    REJECTED = {'_status': 401, 'success': False, 'result': None, 'errors': [{'code': 10101, 'message': 'bad token'}]}
    SENDING_LIST = '/zones/' + 'c' * 32 + '/email/sending/subdomains?per_page=50&page=1'

    def run_printed(self, err, key, stdin):
        """Run the one `config set KEY` command printed in `err`, exactly as printed, with `stdin`."""
        commands = re.findall(r'(cmail (?:--config (?:\'[^\']*\'|\S+) )?config set ' + key + r' --stdin)', err)
        self.assertEqual(len(set(commands)), 1, err)
        words = shlex.split(commands[0])
        result = subprocess.run([str(BIN), *words[1:]], input=stdin, capture_output=True, text=True,
                                env=self.env, cwd=self.home, timeout=20)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return commands[0]

    def test_sending_hints_after_api_errors_name_the_domains_file(self):
        default = self.default.read_bytes()
        printed = f"cmail --config '{self.own}' config set CF_SENDING_TOKEN --stdin"
        cases = (
            # notify: the send is refused.
            (self.ORG, ('notify', 'done', '--to', OWNER), 1, {'POST /accounts/' + 'd' * 32 + '/email/sending/send': self.REJECTED}),
            # sending enable: the subdomain list is refused.
            (self.ORG + 'CF_ZONE_ID=' + 'c' * 32 + '\n', ('sending', 'enable', '--dry-run'), 1, {self.SENDING_LIST: self.REJECTED}),
            # The read-only plan without a sending token says how to set one.
            (self.ORG.replace('CF_SENDING_TOKEN=send-org\n', ''), ('sending', 'enable', '--dry-run'), 0, {}),
        )
        for text, args, code, fixtures in cases:
            with self.subTest(args=args, code=code):
                self.private(self.own, text)
                self.answer(**fixtures)
                out, err = self.cmail(*args, '--domain', 'example.org', code=code)
                shown = out + err
                self.assertIn(printed, shown)
                self.assertNotIn('cmail config set', shown)
                self.assertEqual(self.run_printed(shown, 'CF_SENDING_TOKEN', 'send-new\n'), printed)
                self.assertIn("CF_SENDING_TOKEN='send-new'\n", self.own.read_text())
                self.assertEqual(self.default.read_bytes(), default)
        # The plan's other step names the file too.
        self.assertIn(f"Run cmail --config '{self.own}' sending enable in a terminal", shown)

    def test_onboarding_hints_after_a_refused_send_name_the_domains_file(self):
        self.private(self.own, self.ORG + 'CF_ZONE_ID=' + 'c' * 32 + '\n')
        unknown = dict(self.REJECTED, _status=403, errors=[{'code': 10000, 'message': 'forbidden'}])
        self.answer(**{self.SENDING_LIST: {'success': True, 'result': []},
                       'POST /accounts/' + 'd' * 32 + '/email/sending/send': unknown})
        _, err = self.cmail('notify', 'done', '--to', OWNER, '--domain', 'example.org', code=1)
        program = f"cmail --config '{self.own}'"
        self.assertIn(f"legacy routing path; run {program} sending enable", err)
        self.assertIn(f"onboard first: {program} sending enable", err)
        self.assertNotIn('cmail sending enable', err)

    def test_a_rejected_pasted_sending_token_hint_names_the_domains_file(self):
        self.private(self.own, self.ORG.replace('CF_SENDING_TOKEN=send-org\n', '') + 'CF_ZONE_ID=' + 'c' * 32 + '\n')
        self.answer(**{self.SENDING_LIST: self.REJECTED})
        default = self.default.read_bytes()
        out, err = self.typed('sending', 'enable', '--domain', 'example.org', '--dmarc', 'reject', text='send-bad\n\x04', code=1)
        printed = f"cmail --config '{self.own}' config set CF_SENDING_TOKEN --stdin"
        self.assertIn('sending token rejected — replace CF_SENDING_TOKEN (' + printed + ')', out + err)
        self.assertNotIn('cmail config set', out + err)
        self.run_printed(out + err, 'CF_SENDING_TOKEN', 'send-new\n')
        self.assertIn("CF_SENDING_TOKEN='send-new'\n", self.own.read_text())
        self.assertEqual(self.default.read_bytes(), default)

    def test_setup_creates_a_file_for_a_new_domain(self):
        before = self.files()
        _, err = self.cmail('setup', '--domain', 'Example.org', '--destination', OWNER, terminal=True,
                            env={'CLOUDFLARE_API_TOKEN': 'token-org'})
        self.assertIn(f'example.org gets its own configuration file; {self.default} is not changed', err)
        self.assertIn(f'created {self.own}', err)
        self.assertIn('Cloudflare token verified and saved to domains/example.org.env\n', err)
        self.assertIn(f'CLOUDFLARE_API_TOKEN is exported and used instead of the value in {self.own}', err)
        self.assertNotIn('token-org', err)
        text = self.own.read_text()
        for line in ("DOMAIN='example.org'", f"DEST_EMAIL='{OWNER}'", "CLOUDFLARE_API_TOKEN='token-org'", "CF_ZONE_ID='" + 'c' * 32 + "'"):
            self.assertIn(line + '\n', text)
        self.assertMode(self.own, 0o600)
        self.assertMode(self.own.parent, 0o700)
        self.assertEqual({name: body for name, body in self.files().items() if name != str(self.own.relative_to(self.home))}, before)
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-org')})
        # The next run finds the file and does not announce a new one.
        _, err = self.cmail('setup', '--domain', 'example.org', terminal=True)
        self.assertNotIn('gets its own configuration file', err)

    def test_setup_asks_for_what_a_new_domain_needs(self):
        # Nothing is taken over from the default file: the token may not be meant for this domain.
        _, err = self.typed('setup', '--domain', 'example.org', text='\n', code=1)
        self.assertIn('DEST_EMAIL is required', err)
        self.assertIn(f"use: cmail --config '{self.own}'\n", err)
        self.assertNotIn('token-com', self.own.read_text())
        self.assertFalse(self.calls.exists())

    def test_the_first_domain_creates_domains_json_on_a_fresh_start(self):
        store = self.default.with_name('domains.json')
        record = {'destination': OWNER, 'addresses': ['hello'], 'registrar': 'manual', 'zone_id': 'c' * 32}
        options = ('--destination', OWNER, '--addresses', 'hello', '--registrar', 'manual')
        ways = ((('--domain', 'Example.org', *options), '', {}), (options, 'Example.org\n', {}), (options, '', {'DOMAIN': 'example.org'}),
                (('--domain', 'example.org', *options), '', {'CMAIL_CONFIG': str(self.default)}),
                (('--domain', 'example.org', *options[2:]), OWNER + '\n', {}), (options[2:], OWNER + '\nexample.org\n', {}))
        for text in (None, 'DOMAIN=\n', 'CLOUDFLARE_API_TOKEN=token-org\n'):
            for args, answers, env in ways:
                with self.subTest(text=text, args=args, env=env):
                    self.default.unlink(missing_ok=True)
                    store.unlink(missing_ok=True)
                    if text is not None:
                        self.private(self.default, text)
                    token = '' if text and 'token-org' in text else 'token-org\n'
                    out, err = self.typed('setup', *args, text=answers + token, env=env)
                    self.assertIn('hello@example.org -> ' + OWNER, out)
                    created = f'{self.default} and {store}' if text is None else store
                    self.assertIn(f'created {created}\n', err)
                    self.assertEqual(json.loads(store.read_text()), {'version': 1, 'domains': {'example.org': record}, 'default': 'example.org'})
                    saved = self.default.read_text()
                    self.assertIn('token-org', saved)
                    self.assertNotRegex(saved, r'(?m)^(DOMAIN|DEST_EMAIL|ADDRESSES|REGISTRAR|GDDY_ENV|CF_ZONE_ID)=.')
                    for path in (self.default, store):
                        self.assertMode(path, 0o600)
                    self.assertFalse(self.own.parent.exists())
                    self.assertIn('hello@example.org', self.cmail('list')[0])

    def test_a_first_setup_that_stops_once_the_domain_is_known_goes_on_from_there(self):
        self.default.unlink()
        _, err = self.typed('setup', '--domain', 'example.org', '--addresses', 'hello', code=1)
        self.assertIn('DEST_EMAIL is required', err)
        self.assertIn('rerun cmail --domain example.org setup', err)
        self.assertFalse(self.calls.exists())
        out, _ = self.typed('setup', text=OWNER + '\ntoken-org\n')
        self.assertIn('hello@example.org -> ' + OWNER, out)
        saved = json.loads(self.default.with_name('domains.json').read_text())
        self.assertEqual(saved['domains'], {'example.org': {'addresses': ['hello'], 'destination': OWNER, 'zone_id': 'c' * 32}})

    def test_setup_still_uses_one_file_where_v080_did(self):
        store = self.default.with_name('domains.json')
        for text, option in ((config('example.org', 'token-org'), ()), ('ADDRESSES=hello\n', ()), (None, ('--config', self.default)),
                             ('DOMAIN=\n', ('--config', self.default)), (None, ('--config', self.home / 'work.env'))):
            with self.subTest(text=text, option=option):
                path = Path(option[1]) if option else self.default
                path.unlink(missing_ok=True)
                if text is not None:
                    self.private(path, text)
                self.typed('setup', *option, '--domain', 'example.org', '--destination', OWNER, env={'CLOUDFLARE_API_TOKEN': 'token-org'})
                saved = path.read_text().replace("'", '')
                for line in ('DOMAIN=example.org', 'DEST_EMAIL=' + OWNER, 'CLOUDFLARE_API_TOKEN=token-org', 'CF_ZONE_ID=' + 'c' * 32):
                    self.assertIn(line + '\n', saved)
                self.assertFalse(store.exists())
                self.assertFalse(self.own.parent.exists())

    def test_a_stop_before_the_domain_is_known_saves_nothing(self):
        store = self.default.with_name('domains.json')
        work = self.home / 'new/work.env'
        answers = ('--addresses', 'info', '--registrar', 'manual')
        empty = json.dumps({'version': 1})
        for text, records, option in ((None, None, ()), ('CLOUDFLARE_API_TOKEN=token-org\n', None, ()), ('ADDRESSES=hello\n', None, ()),
                                      (None, None, ('--config', work)), ('CLOUDFLARE_API_TOKEN=token-org\n', empty, ()), (None, empty, ())):
            for typed, code, message in ((OWNER + '\n\x04', 1, 'DOMAIN input unavailable'), (OWNER + '\n\n', 1, 'DOMAIN is required'),
                                         (OWNER + '\nhttps://example.org\n', 3, 'DOMAIN must be a domain name')):
                with self.subTest(text=text, records=records, option=option, message=message):
                    for path, body in ((self.default, text), (store, records)):
                        path.unlink(missing_ok=True)
                        if body is not None:
                            self.private(path, body)
                    before = {path: path.read_bytes() for path in self.default.parent.iterdir()}
                    _, err = self.typed('setup', *option, *answers, text=typed, code=code)
                    self.assertIn(message, err)
                    self.assertEqual({path: path.read_bytes() for path in self.default.parent.iterdir()}, before)
                    self.assertFalse(work.parent.exists())
                    self.assertFalse(self.calls.exists())
                    # Settings that config set saves in .env would end a fresh start.
                    if text != 'ADDRESSES=hello\n' and not option:
                        self.assertNotIn('config set', err)
                        self.assertIn('setup --destination EMAIL --addresses LIST', err)

    def test_setup_that_is_refused_or_a_preview_creates_no_file(self):
        before = self.files()
        for args, env, code in ((('--dry-run',), {}, 0), ((), {'DRY_RUN': '1'}, 0), ((), {}, 2)):
            with self.subTest(args=args, env=env):
                out, err = self.cmail('setup', '--domain', 'example.org', *args, env=env, code=code)
                self.assertEqual(f'this preview uses {self.default}' in err, code == 0, err)
                self.assertEqual('hello@example.org\tready' in out, code == 0, out)
                self.assertEqual(self.files(), before)
                self.assertFalse(self.own.parent.exists())

    def test_a_domain_without_a_file(self):
        before = self.files()
        for args in (('notify', 'done'), ('sending', 'enable', '--dry-run'), ('send-as',), ('config', 'show'),
                     ('config', 'check'), ('config', 'set', 'DEST_EMAIL', 'new@example.net')):
            with self.subTest(args=args):
                out, err = self.cmail(*args, '--domain', 'Example.org', code=3)
                self.assertEqual(out, '')
                self.assertIn('example.org has no configuration file — create it with cmail domains add example.org', err)
        out, _ = self.cmail('doctor', '--domain', 'example.org', '--format', 'json', code=3)
        check = json.loads(out)['data']['checks'][0]
        self.assertEqual((check['message'], check['next']),
                         ('configuration missing', 'Run cmail config init --domain example.org.'))
        self.assertEqual(self.cmail('config', 'path', '--domain', 'example.org')[0], f'{self.own}\n')
        self.assertFalse(self.calls.exists())
        self.assertEqual(self.files(), before)
        # These only need a token that can read the zone, as list always did.
        for args in (('status',), ('list',), ()):
            self.assertIn('hello@example.org', self.cmail(*args, '--domain', 'example.org')[0])
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-com')})
        out, _ = self.cmail('config', 'init', '--domain', 'Example.org')
        self.assertEqual(out, f'Created private configuration: {self.own}\nNext: cmail setup --domain example.org\n')
        self.assertIn("DOMAIN='example.org'\n", self.own.read_text())
        self.assertMode(self.own, 0o600)
        self.assertEqual(self.default.read_bytes(), before[str(self.default.relative_to(self.home))])

    def test_a_missing_token_is_named_with_its_file(self):
        self.cmail('domains', 'add', 'example.org')
        for command in ('list', 'status'):
            with self.subTest(command=command):
                _, err = self.cmail(command, '--domain', 'example.org', code=3)
                self.assertIn(f"CLOUDFLARE_API_TOKEN is not set in {self.own}; run cmail --config '{self.own}' setup first\n", err)

    def test_a_configuration_without_a_domain_leads_to_setup(self):
        self.default.unlink()
        self.cmail('config', 'init')
        cmail = 'cmail --domain DOMAIN'
        for args, again in ((('doctor', '--offline'), ''), (('config', 'check'), 'rerun ')):
            with self.subTest(args=args):
                out, err = self.cmail(*args, '--format', 'json', code=3)
                self.assertEqual(json.loads(out)['data']['checks'][0]['next'], f'Run {cmail} setup, then {again}{cmail} config check.')
                self.assertIn(f'DOMAIN is required; run {cmail} setup first\n', err)

    def test_config_init_says_when_the_file_that_is_there_is_not_for_the_domain(self):
        path = self.home / 'one.env'
        init = lambda *args: self.cmail('config', 'init', '--config', path, *args)[0]
        init()
        out = init('--domain', 'Example.org')
        self.assertIn(f'Configuration already exists: {path}\nIt has no DOMAIN and was not changed.', out)
        self.cmail(*shlex.split(out.split('run: cmail ')[1]))
        self.assertEqual(init('--domain', 'example.org'), f'Configuration already exists: {path}\n')
        self.assertIn('\nIt is for example.org, not for example.net, and was not changed.\n', init('--domain', 'example.net'))

    def test_config_set_changes_only_the_domains_file(self):
        self.private(self.own, self.ORG)
        before = self.default.read_bytes()
        self.cmail('config', 'set', 'DEST_EMAIL', 'new@example.net', '--domain', 'example.org')
        self.assertIn("DEST_EMAIL='new@example.net'\n", self.own.read_text())
        self.assertEqual(self.default.read_bytes(), before)
        # A chosen file goes first, but not for another domain than its own.
        before = self.files()
        for args, env in ((('--config', self.default), {}), ((), {'CMAIL_CONFIG': str(self.default)})):
            _, err = self.cmail('config', 'set', 'NOTIFY_FROM', 'x', '--domain', 'example.org', *args, env=env, code=3)
            self.assertIn(f'{self.default} is for example.com, not for example.org; nothing was saved', err)
        for bad in ('../x.com', 'example'):
            for args in (('init',), ('path',), ('set', 'NOTIFY_FROM', 'x'), ('show',)):
                _, err = self.cmail('config', *args, '--domain', bad, code=3)
                self.assertIn('DOMAIN has an invalid value', err)
        self.assertEqual(self.files(), before)

    def test_config_set_claims_a_file_without_a_domain(self):
        self.private(self.default, 'DOMAIN=\nCF_ZONE_ID=' + 'a' * 32 + '\n')
        self.cmail('config', 'set', 'DEST_EMAIL', OWNER, '--domain', 'Example.org')
        saved = self.default.read_text()
        self.assertEqual(saved, f"CF_ZONE_ID=''\nDOMAIN='example.org'\nDEST_EMAIL='{OWNER}'\n")
        # So the next domain cannot replace the value of this one.
        _, err = self.cmail('config', 'set', 'DEST_EMAIL', 'b@example.net', '--domain', 'example.net', code=3)
        self.assertIn('example.net has no configuration file', err)
        self.assertEqual(self.default.read_text(), saved)
        self.cmail('config', 'set', 'DOMAIN', 'example.net', '--domain', 'example.org')
        self.assertIn("DOMAIN='example.net'\n", self.default.read_text())

    def test_config_init_names_the_file_it_made(self):
        chosen = self.home / 'chosen.env'
        out, _ = self.cmail('config', 'init', '--config', chosen, '--domain', 'example.org')
        self.assertEqual(out, f"Created private configuration: {chosen}\nNext: cmail --config '{chosen}' setup\n")
        self.assertIn("DOMAIN='example.org'\n", chosen.read_text())
        self.assertEqual(self.cmail('config', 'init', '--config', chosen)[0], f'Configuration already exists: {chosen}\n')

    def test_a_chosen_file_with_a_domain(self):
        self.private(self.own, self.ORG)
        chosen = self.home / 'chosen.env'
        for args, env in ((('--config', chosen), {}), ((), {'ENV_FILE': str(chosen)})):
            with self.subTest(args=args):
                self.private(chosen, config('example.com', 'token-chosen'))
                before = {name: body for name, body in self.files().items() if name != 'chosen.env'}
                out, _ = self.cmail('status', '--domain', 'example.org', '--format', 'json', *args, env=env)
                self.assertEqual(json.loads(out)['data']['zone']['name'], 'example.org')
                _, err = self.cmail('setup', '--domain', 'example.org', *args, env=env, terminal=True)
                self.assertNotIn('gets its own configuration file', err)
                self.assertIn("DOMAIN='example.org'\n", chosen.read_text())
                self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-chosen')})
                self.assertEqual({name: body for name, body in self.files().items() if name != 'chosen.env'}, before)

    def test_exported_variables_that_override_a_domains_file_are_named(self):
        self.private(self.own, self.ORG)
        env = {'CLOUDFLARE_API_TOKEN': 'token-env', 'DEST_EMAIL': 'env@example.net', 'DOMAIN': 'example.com', 'REGISTRAR': 'manual'}
        warning = f'DEST_EMAIL, CLOUDFLARE_API_TOKEN are exported and used instead of the value in {self.own}; unset them'
        for args in (('status',), ('list',), ('config', 'show'), ('doctor', '--offline'), ('--quiet', 'status')):
            with self.subTest(args=args):
                out, err = self.cmail(*args, '--domain', 'example.org', '--format', 'json', env=env)
                json.loads(out)
                self.assertIn(warning, err)
                self.assertNotIn('token-env', err)
        # --config can name the same file, and then DOMAIN goes before it too.
        self.assertIn('DOMAIN, DEST_EMAIL, CLOUDFLARE_API_TOKEN are exported', self.cmail('config', 'show', '--config', self.own, env=env)[1])
        self.assertIn('DEST_EMAIL is exported and used', self.cmail('config', 'show', '--domain', 'example.com', env={'DEST_EMAIL': 'env@example.net'})[1])
        # An option goes before the variable, so only the others are named.
        _, err = self.cmail('setup', '--domain', 'example.org', '--dry-run', '--destination', OWNER, env=env)
        self.assertIn('CLOUDFLARE_API_TOKEN is exported and used', err)
        self.assertNotIn('exported', self.cmail('doctor', '--domain', 'example.net', env=env, code=3)[1])
        # No warning when nothing differs, when the file is not read, or for a chosen file or the default one on its own.
        chosen = self.home / 'chosen.env'
        self.private(chosen, config('example.org', 'token-org'))
        for args, exported in ((('status', '--domain', 'example.org'), {'CLOUDFLARE_API_TOKEN': 'token-org', 'DOMAIN': 'example.com'}),
                               (('config', 'set', 'NOTIFY_FROM', 'x', '--domain', 'example.org'), env),
                               (('config', 'show', '--domain', 'example.org', '--config', chosen), env),
                               (('config', 'show'), env), (('list',), {'CLOUDFLARE_API_TOKEN': 'token-env'})):
            with self.subTest(args=args):
                self.assertEqual(self.cmail(*args, env=exported)[1], '')

    def test_commands_without_a_domain_refuse_the_option(self):
        for args in (('domains', 'list'), ('domains', 'add', 'example.net'), ('completion', 'bash')):
            _, err = self.cmail(*args, '--domain', 'example.org', code=2)
            self.assertIn('does not accept --domain', err)
        for shell in ('bash', 'zsh', 'fish'):
            self.assertIn('domain', self.cmail('completion', shell)[0])

    def store(self, *domains, path=None):
        """Switch to the split layout, with these domains in domains.json."""
        path = path or self.default.with_name('domains.json')
        self.private(path, json.dumps({'version': 1, 'domains': {domain: {} for domain in domains}}))
        return path

    def test_domains_json_makes_only_the_env_beside_it_split(self):
        work = self.default.with_name('work.env')
        self.private(work, config('example.com', 'token-work'))
        shown = lambda path: json.loads(self.cmail('config', 'show', '--config', path, '--format', 'json')[0])['data']
        self.assertEqual(shown(self.default)['settings']['DOMAIN'], 'example.com')
        store = self.store('example.org')
        data = shown(self.default)
        self.assertEqual((data['settings']['DOMAIN'], data['secrets']['CLOUDFLARE_API_TOKEN']), ('example.org', 'set'))
        self.assertEqual(shown(work)['settings']['DOMAIN'], 'example.com')
        self.assertIn('hello@example.com', self.cmail('list', '--config', work)[0])
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-work')})
        # A domains.json that cannot be used never turns .env back into a single file.
        store.chmod(0o644)
        out, err = self.cmail('list', code=3)
        self.assertEqual(out, '')
        self.assertIn('domains.json must have mode 600; run chmod 600 on it', err)
        self.assertIn('domains.json must have mode 600', self.cmail('doctor', '--offline', code=3)[1])
        self.assertIn('hello@example.com', self.cmail('list', '--config', work)[0])

    def test_domains_json_hides_no_file_in_domains(self):
        self.private(self.own, config('example.org', 'token-org'))
        store = self.store('example.com')
        self.assertIn('hello@example.org', self.cmail('list', '--domain', 'example.org')[0])
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-org')})
        states = lambda: {row['domain']: row['state'] for row in self.domains('list')['domains'] if row['domain']}
        self.assertEqual(states(), {'example.com': 'incomplete', 'example.org': 'ready'})
        # A domain that domains.json has is used from there, with the token in .env.
        self.store('example.com', 'example.org')
        self.assertIn('hello@example.org', self.cmail('list', '--domain', 'example.org')[0])
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-com')})
        self.assertEqual(states(), {'example.com': 'incomplete', 'example.org': 'unused'})
        self.own.unlink()
        self.assertEqual(self.domains('add', 'Example.org'), {'domain': 'example.org', 'path': str(store), 'created': False})
        self.private(self.home / 'copy', config('example.org', 'token-org'))
        self.assertIn(f'example.org is already configured in {store}', self.domains('import', 'copy', code=1))
        self.assertFalse(self.own.exists())

    READY = {'destination': OWNER, 'addresses': ['hello']}

    def records(self, default=None, tokens='CLOUDFLARE_API_TOKEN=token-shared\n', **records):
        """The split layout with these records, for example_org as example.org; a way to read domains.json."""
        self.private(self.default, tokens)
        path = self.default.with_name('domains.json')
        domains = {name.replace('_', '.'): record for name, record in records.items()}
        self.private(path, json.dumps({'version': 1, 'note': 'kept', **({'default': default} if default else {}), 'domains': domains}))
        return path, lambda: json.loads(path.read_text())

    def test_domains_list_shows_each_record_with_its_tokens(self):
        ready = self.READY
        tokens = 'CLOUDFLARE_API_TOKEN=token-shared\nCLOUDFLARE_API_TOKEN__CLIENT=token-client\n'
        path, _ = self.records('example.org', tokens, z_example=ready, example_org={**ready, 'token': 'client'}, new_example={},
                               bad_example={**ready, 'zone_id': 'Pasted-Secret', 'sending_token': 'Pasted-Secret'},
                               lost_example={**ready, 'godaddy_token': 'lost'})
        self.private(self.own.with_name('file.example.env'), config('file.example', 'token-file'))
        self.private(self.own, config('example.org', 'token-unused'))
        own = self.own.parent
        none = {'token': None, 'sending_token': None, 'godaddy_token': None}
        row = lambda domain, state, message='', path=path, default=False, **named: {
            'domain': domain, 'state': state, 'default': default, 'path': str(path), 'message': message, **none, **named}
        rows = self.domains('list', env={'CLOUDFLARE_API_TOKEN': 'token-env', 'DOMAIN': 'z.example'})['domains']
        self.assertEqual(rows, [
            row('z.example', 'ready'), row('example.org', 'ready', default=True, token='client'),
            row('new.example', 'incomplete', 'DEST_EMAIL is required'),
            row('bad.example', 'invalid', 'domains.json: zone_id of bad.example has an invalid value'),
            row('lost.example', 'invalid', 'GDDY_PAT__LOST is not set in .env, and domains.json names it for lost.example; '
                'add the token there, or correct its name in domains.json', godaddy_token='lost'),
            row('example.org', 'unused', 'domains.json has this domain and is used instead', own / 'example.org.env'),
            row('file.example', 'ready', path=own / 'file.example.env')])
        out, err = self.cmail('domains', 'list')
        self.assertEqual(err, '')
        lines = out.splitlines()
        self.assertEqual(lines[0], f'z.example\tready\town\t{path}\t\tshared tokens')
        self.assertEqual(lines[1], f'example.org\tready\tdefault\t{path}\t\ttoken=client')
        self.assertEqual(lines[-1], f"file.example\tready\town\t{own / 'file.example.env'}\t\town tokens")
        self.assertNotRegex(out, 'Pasted-Secret|token-')
        # The only domain is the default one too. One that the file names wrongly is reported, and hides nothing.
        self.records(example_org=ready)
        (self.own).unlink()
        self.assertEqual([r['default'] for r in self.domains('list')['domains']], [True, False])
        self.records('gone.example', example_org=ready)
        out, err = self.cmail('domains', 'list')
        self.assertIn('example.org\tready\town\t', out)
        self.assertIn('"default" is not one of its domains; to correct it, run cmail domains default DOMAIN', ' '.join(err.split()))
        # Without the shared token no domain that uses it is ready.
        self.default.unlink()
        self.assertEqual(self.domains('list')['domains'][0]['message'], 'CLOUDFLARE_API_TOKEN is required')
        self.assertFalse(self.calls.exists())

    def test_a_file_with_the_wrong_mode_gets_the_command_that_corrects_it(self):
        self.default.chmod(0o644)
        for path in (self.default, self.default.with_name('domains.json')):
            with self.subTest(path=path):
                err = self.cmail('list', code=3)[1]
                self.shell(f"chmod 600 '{path}'", err)
                self.assertMode(path, 0o600)
                self.records('example.org', example_org=self.READY)[0].chmod(0o644)
        # A narrow terminal shows it on one line too, also with spaces in the path.
        path = self.home / 'a directory with a long name/and a file with a long name too.env'
        self.private(path, config('example.org', 'token-org'))
        path.chmod(0o644)
        _, err = self.cmail('list', '--config', path, env={'FORCE_COLOR': '1', 'NO_COLOR': '1', 'COLUMNS': '40'}, code=3)
        self.shell(f"chmod 600 '{path}'", err)
        self.assertMode(path, 0o600)

    def test_a_field_that_cmail_does_not_know_is_named(self):
        self.records('example.org', example_org={**self.READY, 'adresses': ['hello'], 'Pasted-Secret': 'x'})
        for args in (('config', 'check'), ('config', 'show'), ('domains', 'list')):
            with self.subTest(args=args):
                out, err = self.cmail(*args)
                self.assertIn('domains.json: adresses of example.org is not a setting this cmail knows, so it is ignored\n', err)
                self.assertIn('domains.json: a field of example.org is not a setting', err)
                self.assertNotIn('Pasted-Secret', out + err)
        self.assertNotIn('adresses', self.cmail('list')[1])

    def test_an_error_in_the_shared_env_names_that_file(self):
        self.records('example.org', example_org=self.READY)
        with self.default.open('a') as file:
            file.write('oops this is wrong\n')
        reason = re.compile(re.escape(str(self.default)) + r': line \d+: use NAME=value')
        self.assertRegex(self.domains('list')['domains'][0]['message'], reason)
        for args in (('list',), ('status',), ('config', 'check')):
            with self.subTest(args=args):
                self.assertRegex(self.cmail(*args, code=3)[1], reason)

    def test_domains_add_creates_a_record_that_uses_the_shared_token(self):
        path, read = self.records()
        env = self.default.read_bytes()
        out, _ = self.cmail('domains', 'add', 'Example.org')
        self.assertEqual(out, f'Added example.org to {path}. It uses the shared tokens in {self.default}.\n'
                              'The default domain is example.org.\nNext: cmail setup --domain example.org\n')
        self.assertEqual(read(), {'version': 1, 'note': 'kept', 'default': 'example.org', 'domains': {'example.org': {}}})
        self.assertEqual(self.domains('add', 'example.com'), {'domain': 'example.com', 'path': str(path), 'created': True})
        self.assertEqual((read()['default'], list(read()['domains'])), ('example.org', ['example.org', 'example.com']))
        before = path.read_bytes()
        self.assertEqual(self.cmail('domains', 'add', 'example.org')[0], f'example.org is already in {path}\n')
        self.assertEqual((path.read_bytes(), self.default.read_bytes()), (before, env))
        self.assertMode(path, 0o600)
        self.assertFalse(self.own.parent.exists())
        self.assertFalse(self.calls.exists())
        self.assertIn('hello@example.com', self.cmail('list', '--domain', 'example.com')[0])
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-shared')})

    def test_domains_add_keeps_the_domain_that_commands_use(self):
        # With two domains and no default, commands would stop to ask which one.
        _, read = self.records(example_org=self.READY)
        self.assertIn('The default domain is example.org.\n', self.cmail('domains', 'add', 'example.com')[0])
        self.assertEqual(read()['default'], 'example.org')
        self.assertIn('hello@example.org', self.cmail('list')[0])
        # There is none to keep when the file has several, or a default that is wrong.
        for default in (None, 'gone.example'):
            with self.subTest(default=default):
                _, read = self.records(default, example_org=self.READY, example_com=self.READY)
                self.assertNotIn('The default domain', self.cmail('domains', 'add', 'example.net')[0])
                self.assertEqual(read().get('default'), default)

    def test_domains_add_does_not_hide_a_file_in_domains(self):
        path, _ = self.records(example_com=self.READY)
        self.private(self.own, config('example.org', 'token-org'))
        before = path.read_bytes()
        self.assertEqual(self.domains('add', 'example.org'), {'domain': 'example.org', 'path': str(self.own), 'created': False})
        self.assertEqual(path.read_bytes(), before)

    def test_domains_add_at_the_same_time_loses_none(self):
        path, read = self.records()
        names = [f'{letter}.example' for letter in 'abcdef']
        with self.lock(path):
            started = [self.start('domains', 'add', name) for name in names]
            time.sleep(0.5)
            self.assertEqual([process.poll() for process in started], [None] * len(started))
        for process in started:
            self.finish(process)
        self.assertEqual(sorted(read()['domains']), names)
        self.assertIn(read()['default'], names)

    def test_the_next_command_after_domains_add_is_for_the_record(self):
        for env, cmail in (({}, 'cmail'), ({'CMAIL_CONFIG': 'work.env'}, f"cmail --config '{self.default}'")):
            with self.subTest(env=env):
                _, read = self.records(example_com=self.READY)
                out, _ = self.cmail('domains', 'add', 'example.org', env=env)
                command = f'{cmail} setup --domain example.org'
                self.assertTrue(out.endswith(f'Next: {command}\n'), out)
                self.paste(command + f' --destination {OWNER} --addresses hello', out + f' --destination {OWNER} --addresses hello', env=env)
                self.assertEqual(read()['domains']['example.org']['zone_id'], 'c' * 32)

    def source(self, domain, cf='', sending='', godaddy='', extra=''):
        """A file to import for a domain, with these tokens."""
        path = self.home / ('.env-' + domain)
        self.private(path, config(domain, cf) + f'CF_SENDING_TOKEN={sending}\nGDDY_PAT={godaddy}\n{extra}')
        return path

    def saved_tokens(self):
        """What .env has a value for, read as a shell reads it."""
        lines = [shlex.split(line, comments=True) for line in self.default.read_text().splitlines()]
        return dict(word.split('=', 1) for words in lines for word in words if not word.endswith('='))

    def everything(self):
        """Every file under the home directory with its content and mode."""
        return {str(p): (p.read_bytes(), oct(p.stat().st_mode)) for p in self.home.rglob('*') if p.is_file()}

    def assertUses(self, domain, token):
        self.tokens()
        self.assertIn('hello@' + domain, self.cmail('list', '--domain', domain)[0])
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer ' + token)})

    NAMES = {'token': None, 'sending_token': None, 'godaddy_token': None}

    def test_domains_import_matches_a_token_with_the_shared_one(self):
        for shared, saved, name, set_now in (
                ('', {'CLOUDFLARE_API_TOKEN': 'token-org'}, None, ['CLOUDFLARE_API_TOKEN']),
                ('CLOUDFLARE_API_TOKEN=\n', {'CLOUDFLARE_API_TOKEN': 'token-org'}, None, ['CLOUDFLARE_API_TOKEN']),
                ('CLOUDFLARE_API_TOKEN=token-org\n', {'CLOUDFLARE_API_TOKEN': 'token-org'}, None, []),
                ('CLOUDFLARE_API_TOKEN=token-com\n',
                 {'CLOUDFLARE_API_TOKEN': 'token-com', 'CLOUDFLARE_API_TOKEN__EXAMPLE_ORG': 'token-org'}, 'example_org', [])):
            with self.subTest(shared=shared):
                path, read = self.records('example.com', '# mine\n' + shared, example_com=self.READY)
                source = self.source('example.org', 'token-org')
                # An exported token is not saved anywhere, so it is not compared either.
                out, err = self.cmail('domains', 'import', '.env-example.org', '--format', 'json',
                                      env={'CLOUDFLARE_API_TOKEN': 'token-org', 'CF_SENDING_TOKEN': 'token-env'})
                self.assertEqual(json.loads(out)['data'], {
                    'imported': [{'domain': 'example.org', 'path': str(path), 'source': source.name, **self.NAMES, 'token': name}],
                    'new_default': None, 'new_shared_tokens': set_now})
                self.assertNotIn('token-', out + err)
                self.assertEqual(self.saved_tokens(), saved)
                self.assertTrue(self.default.read_text().startswith('# mine\n'))
                named = {'token': name} if name else {}
                self.assertEqual(read(), {'version': 1, 'note': 'kept', 'default': 'example.com',
                                          'domains': {'example.com': self.READY, 'example.org': {**self.READY, **named}}})
                self.assertMode(self.default, 0o600)
                self.assertMode(path, 0o600)
                self.assertUses('example.org', 'token-org')
                self.assertUses('example.com', saved['CLOUDFLARE_API_TOKEN'])
        self.assertFalse(self.own.parent.exists())

    def test_domains_import_matches_each_kind_of_token_and_says_which_one_is_used(self):
        # A token can hold any printable text, and the same text under another key is another token.
        odd = 'token-\'$(id)\' "\\ #'
        path, read = self.records(tokens='CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN=token-send\n')
        self.source('example.org', shlex.quote(odd), 'token-send', 'token-shared')
        self.source('example.com')
        out, err = self.cmail('domains', 'import', '.env-example.org', '.env-example.com')
        self.assertEqual(out, f'Imported example.org: {path}\n'
                              '  CLOUDFLARE_API_TOKEN: CLOUDFLARE_API_TOKEN__EXAMPLE_ORG, added to .env\n'
                              '  CF_SENDING_TOKEN: the shared token, the same as in the file\n'
                              '  GDDY_PAT: now the shared token, for every domain without one of its own\n'
                              f'Imported example.com: {path}\n'
                              '  CLOUDFLARE_API_TOKEN: the shared token, because the file has none\n'
                              '  CF_SENDING_TOKEN: the shared token, because the file has none\n'
                              '  GDDY_PAT: the shared token, because the file has none\n'
                              'The default domain is example.org.\n')
        self.assertIn('The original files are unchanged; they still hold their tokens.', err)
        self.assertNotRegex(out + err, 'token-|These are copies')
        self.assertEqual(self.saved_tokens(), {'CLOUDFLARE_API_TOKEN': 'token-shared', 'CF_SENDING_TOKEN': 'token-send',
                                               'GDDY_PAT': 'token-shared', 'CLOUDFLARE_API_TOKEN__EXAMPLE_ORG': odd})
        self.assertEqual(read()['domains'], {'example.org': {**self.READY, 'token': 'example_org'}, 'example.com': self.READY})
        self.assertUses('example.org', odd)
        self.assertUses('example.com', 'token-shared')

    def test_domains_import_never_takes_a_name_that_is_used(self):
        tokens = 'CLOUDFLARE_API_TOKEN=token-shared\nCLOUDFLARE_API_TOKEN__EXAMPLE_ORG=token-other\n'
        # lost.example names a token that .env does not have, in a record that cmail refuses.
        _, read = self.records(None, tokens, lost_example={'token': 'example_org_2', 'zone_id': 7})
        self.source('example.org', 'token-org')
        for name in ('a-b.com', 'a.b.com'):
            self.source(name, 'token-' + name)
        self.assertEqual([row['token'] for row in self.domains('import', '.env-example.org', '.env-a-b.com', '.env-a.b.com')['imported']],
                         ['example_org_3', 'a_b_com', 'a_b_com_2'])
        key = 'CLOUDFLARE_API_TOKEN'
        saved = {key: 'token-shared', key + '__EXAMPLE_ORG': 'token-other', key + '__EXAMPLE_ORG_3': 'token-org',
                 key + '__A_B_COM': 'token-a-b.com', key + '__A_B_COM_2': 'token-a.b.com'}
        self.assertEqual(self.saved_tokens(), saved)
        self.assertUses('example.org', 'token-org')
        # Once the domain is removed, the same token is found under its name again.
        self.domains('remove', 'example.org', '--yes')
        env = self.default.read_bytes()
        self.assertIn('CLOUDFLARE_API_TOKEN: CLOUDFLARE_API_TOKEN__EXAMPLE_ORG_3, which .env has already\n',
                      self.cmail('domains', 'import', '.env-example.org')[0])
        self.assertEqual(self.default.read_bytes(), env)
        self.assertEqual(read()['domains']['example.org']['token'], 'example_org_3')

    def test_domains_import_without_env_creates_it_from_all_files(self):
        path, read = self.records()
        self.default.unlink()
        self.source('example.com')
        self.source('example.org', 'token-org', 'token-send')
        data = self.domains('import', '.env-example.com', '.env-example.org')
        self.assertEqual([{**self.NAMES, **row} for row in data['imported']],
                         [{'domain': d, 'path': str(path), 'source': '.env-' + d, **self.NAMES} for d in ('example.com', 'example.org')])
        self.assertEqual((data['new_default'], data['new_shared_tokens']), ('example.com', ['CLOUDFLARE_API_TOKEN', 'CF_SENDING_TOKEN']))
        self.assertEqual(read()['default'], 'example.com')
        self.assertTrue(self.default.read_text().startswith('# cmail tokens.'))
        self.assertMode(self.default, 0o600)
        # The file for example.com has no token, and that for example.org set the shared one after it.
        for domain in ('example.com', 'example.org'):
            self.assertUses(domain, 'token-org')

    def test_domains_import_keeps_the_domain_that_commands_use(self):
        _, read = self.records(example_com=self.READY)
        for name in ('example.org', 'example.net'):
            self.source(name)
        self.assertEqual(self.domains('import', '.env-example.org', '.env-example.net')['new_default'], 'example.com')
        self.assertEqual(read()['default'], 'example.com')
        self.assertIn('hello@example.com', self.cmail('list')[0])

    def test_domains_import_saves_every_setting_of_the_file(self):
        _, read = self.records()
        self.private(self.home / 'full', f'DOMAIN=Example.org\nDEST_EMAIL={OWNER}\nADDRESSES="hello, contact"\nNOTIFY_FROM=alerts\n'
                     f"SAVED_INBOXES='hello@example.org:{OWNER},me@example.net'\nREGISTRAR=godaddy\nGDDY_ENV=ote\n"
                     f"CF_ZONE_ID={'c' * 32}\nCF_ACCOUNT_ID={'d' * 32}\nDRY_RUN=0\n")
        # An empty value is kept where a missing one would become hello or prod.
        self.private(self.home / 'empty', 'DOMAIN=example.net\nDEST_EMAIL=\nADDRESSES=\nNOTIFY_FROM=\nREGISTRAR=\nGDDY_ENV=\nDRY_RUN=\n')
        self.assertNotIn('DRY_RUN', self.cmail('domains', 'import', 'full', 'empty')[1])
        self.assertEqual(read()['domains'], {
            'example.org': {'destination': OWNER, 'addresses': ['hello', 'contact'], 'notify_from': 'alerts',
                            'saved_inboxes': {'hello@example.org': [OWNER, 'me@example.net']}, 'registrar': 'godaddy',
                            'godaddy_env': 'ote', 'zone_id': 'c' * 32, 'account_id': 'd' * 32},
            'example.net': {'addresses': [], 'godaddy_env': ''}})

    def test_domains_import_names_what_it_leaves_out(self):
        self.records()
        source = self.source('example.org', extra='DRY_RUN=1\nCF_SENDING_TOKEN__CLIENT=token-client\nGDDY_PAT__B=token-b\nGDDY_PAT__C=\n')
        source.chmod(0o644)
        out, err = self.cmail('domains', 'import', '.env-example.org')
        err = ' '.join(err.split())
        self.assertIn('.env-example.org has mode 644, so other users may be able to read the tokens in it', err)
        self.assertIn('.env-example.org has DRY_RUN=1, which is not imported, so example.org is not limited to a preview '
                      '— to see one first, add --dry-run to a command', err)
        self.assertIn('not imported from .env-example.org: CF_SENDING_TOKEN__CLIENT, GDDY_PAT__B — if a domain needs a named token', err)
        self.assertNotIn('token-', out + err)
        self.assertEqual(self.saved_tokens(), {'CLOUDFLARE_API_TOKEN': 'token-shared'})
        self.assertIn('requires terminal input', self.cmail('setup', '--domain', 'example.org', code=2)[1])

    def test_domains_import_to_domains_json_takes_all_files_or_none(self):
        path, _ = self.records(example_com=self.READY)
        self.private(self.own.with_name('file.example.env'), config('file.example', 'token-file'))
        self.source('example.org', 'token-org', 'token-send')
        bad = {'no-domain': ('CLOUDFLARE_API_TOKEN=token-x\n', 3, 'DOMAIN is required'),
               'syntax': ('DOMAIN=$(id)\n', 3, 'line 1: expansions/commands are not allowed'),
               'value': ('DOMAIN=example.net\nCF_ZONE_ID=token-value\n', 3, 'CF_ZONE_ID has an invalid value'),
               'record': (config('Example.com', 'token-x'), 1, f'example.com is already configured in {path}'),
               'file': (config('file.example', 'token-x'), 1, f"file.example is already configured in {self.own.with_name('file.example.env')}"),
               'twice': (config('EXAMPLE.org', 'token-x'), 1, '.env-example.org is for example.org too')}
        for name, (text, code, message) in bad.items():
            with self.subTest(name=name):
                self.private(self.home / name, text)
                before = self.everything()
                err = self.domains('import', '.env-example.org', name, code=code)
                self.assertIn(f'nothing was imported — {name}: {message}', err)
                self.assertNotIn('token-', err)
                self.assertEqual(self.everything(), before)
        # The sources stay as they are when everything is imported too.
        (self.home / '.env-example.org').chmod(0o400)
        before = self.everything()
        self.domains('import', '.env-example.org')
        after = self.everything()
        self.assertEqual({name for name in after if after[name] != before.get(name)}, {str(path), str(self.default)})
        self.assertEqual(len(after), len(before))

    def test_domains_import_checks_the_files_again_once_no_program_writes(self):
        path, read = self.records()
        self.source('example.org', 'token-org')
        env = self.default.read_bytes()
        for place in (path, self.own):
            with self.subTest(place=place):
                self.records()
                with self.lock(path):
                    waiting = self.start('domains', 'import', '.env-example.org')
                    time.sleep(0.5)
                    self.assertIsNone(waiting.poll())
                    if place == path:
                        self.records(example_org={'notify_from': 'alerts'})
                    else:
                        self.private(place, config('example.org', 'token-file'))
                    before = path.read_bytes()
                _, err = self.finish(waiting, code=1)
                self.assertIn(f'nothing was imported — .env-example.org: example.org is already configured in {place}',
                              ' '.join(err.split()))
                self.assertEqual((path.read_bytes(), self.default.read_bytes()), (before, env))
        # Programs that change the same files at once lose nothing.
        self.own.unlink()
        self.records()
        names = ['a-b.com', 'a.b.com', 'c.example']
        for name in names:
            self.source(name, 'token-' + name)
        with self.lock(path):
            started = [self.start('domains', 'import', '.env-' + name) for name in names] + [self.start('domains', 'add', 'd.example')]
            time.sleep(0.5)
            self.assertEqual([process.poll() for process in started], [None] * len(started))
        for process in started:
            self.finish(process)
        saved, domains = self.saved_tokens(), read()['domains']
        self.assertEqual(sorted(domains), [*names, 'd.example'])
        for name in names:
            self.assertEqual(saved['CLOUDFLARE_API_TOKEN__' + domains[name]['token'].upper()], 'token-' + name)

    def test_domains_import_without_domains_json_only_copies(self):
        text = config('example.org', 'token-org') + 'DRY_RUN=1\nGDDY_PAT__CLIENT=token-client\n'
        self.private(self.home / '.env-example.org', text)
        before = self.default.read_bytes()
        out, err = self.cmail('domains', 'import', '.env-example.org')
        self.assertEqual(out, f'Imported example.org: {self.own}\n')
        self.assertEqual(err.strip(), 'These are copies; the original files are unchanged.')
        self.assertEqual((self.own.read_text(), self.default.read_bytes()), (text, before))
        self.assertFalse(self.default.with_name('domains.json').exists())

    def test_domains_remove_deletes_only_the_record(self):
        named = {**self.READY, 'token': 'client', 'sending_token': 'both', 'godaddy_token': 'lost', 'later': 'field'}
        tokens = ('CLOUDFLARE_API_TOKEN=token-shared\nCLOUDFLARE_API_TOKEN__CLIENT=token-client\n'
                  'CF_SENDING_TOKEN__BOTH=token-both\nGDDY_PAT__CLIENT=token-other\n')
        records = {'a_example': {'later': [1]}, 'example_org': named, 'b_example': {'sending_token': 'both', 'zone_id': 7}, 'c_example': {}}
        path, read = self.records('a.example', tokens, **records)
        before, env = path.read_bytes(), self.default.read_bytes()
        self.assertIn('add --yes', self.domains('remove', 'example.org', code=2))
        for text in ('n\n', '\n'):
            err = self.typed('domains', 'remove', 'example.org', text=text, code=1)[1]
            self.assertIn(f'Remove example.org and its settings from {path}? No token is deleted.', ' '.join(err.split()))
            self.assertIn('nothing was removed', err)
        self.assertEqual(path.read_bytes(), before)
        # Another domain still names CF_SENDING_TOKEN__BOTH, in a record that cmail refuses, and GDDY_PAT__LOST is not there.
        self.assertEqual(self.domains('remove', 'Example.org', '--yes'),
                         {'domain': 'example.org', 'path': str(path), 'removed': True, 'new_default': None,
                          'unused_tokens': ['CLOUDFLARE_API_TOKEN__CLIENT']})
        self.assertEqual(read(), {'version': 1, 'note': 'kept', 'default': 'a.example',
                                  'domains': {'a.example': {'later': [1]}, 'b.example': records['b_example'], 'c.example': {}}})
        self.assertEqual(list(read()['domains']), ['a.example', 'b.example', 'c.example'])
        self.assertIn('example.org is not in domains.json', self.domains('remove', 'example.org', '--yes', code=2))
        # A record that cmail refuses can be removed too.
        out, _ = self.typed('domains', 'remove', 'b.example', text='y\n')
        self.assertEqual(out, f'Removed b.example from {path}. Nothing was changed at Cloudflare.\n'
                              f'No domain uses CF_SENDING_TOKEN__BOTH any more; it is still in {self.default}.\n')
        self.assertEqual(self.default.read_bytes(), env)
        self.assertMode(path, 0o600)
        self.assertFalse(self.calls.exists())

    def test_domains_remove_asks_for_a_new_default_domain(self):
        three = {'example_org': self.READY, 'example_com': self.READY, 'example_net': {}}
        path, read = self.records('example.org', **three)
        before = path.read_bytes()
        first = 'example.org is the default domain; nothing was removed — to choose another one first, run cmail domains default DOMAIN'
        for args, text in ((('--yes',), '2\ny\n'), ((), '\n'), ((), '3\n'), ((), '\x04')):
            with self.subTest(args=args, text=text):
                self.assertIn(first, ' '.join(self.typed('domains', 'remove', 'example.org', *args, text=text, code=1)[1].split()))
        self.assertIn(first, ' '.join(self.cmail('domains', 'remove', 'example.org', '--yes', code=1)[1].split()))
        err = self.typed('domains', 'remove', 'example.org', text='2\nn\n', code=1)[1]
        self.assertIn('example.net becomes the default domain', ' '.join(err.split()))
        self.assertEqual(path.read_bytes(), before)
        out, err = self.typed('domains', 'remove', 'example.org', text='2\ny\n')
        self.assertIn('  1) example.com\n  2) example.net\n', err)
        self.assertIn('The default domain is now example.net.\n', out)
        self.assertEqual((read()['default'], list(read()['domains'])), ('example.net', ['example.com', 'example.net']))
        # Only the default one asks, and not when it is the last domain.
        self.cmail('domains', 'remove', 'example.com', '--yes')
        self.assertEqual(self.domains('remove', 'example.net', '--yes')['new_default'], None)
        self.assertEqual(read(), {'version': 1, 'note': 'kept', 'domains': {}})
        self.assertFalse(self.calls.exists())

    def test_a_change_while_domains_remove_asks_is_kept(self):
        path, read = self.records('example.com', example_org=self.READY, example_com=self.READY)
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        process = subprocess.Popen([str(BIN), 'domains', 'remove', 'example.org'], stdin=slave, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, env=self.env, cwd=self.home)
        self.addCleanup(process.kill)
        os.close(slave)
        shown = b''
        while b'[y/N]' not in shown:
            shown += os.read(process.stderr.fileno(), 1024)
        # The question was not about the default domain, which it is now. The lock is free meanwhile.
        self.cmail('domains', 'default', 'example.org')
        before = path.read_bytes()
        os.write(master, b'y\n')
        _, err = process.communicate(timeout=20)
        self.assertEqual(process.returncode, 1, err)
        self.assertIn(b'example.org is the default domain', err)
        self.assertEqual(path.read_bytes(), before)
        self.assertEqual(read()['default'], 'example.org')

    def test_domains_remove_says_that_a_file_in_domains_is_used_again(self):
        path, read = self.records('example.com', example_org=self.READY, example_com=self.READY)
        self.private(self.own, config('example.org', 'token-org'))
        used = f'Commands for example.org then use the settings and tokens in {self.own}.'
        self.assertIn(used, ' '.join(self.typed('domains', 'remove', 'example.org', code=1)[1].split()))
        out, err = self.cmail('domains', 'remove', 'example.org', '--yes')
        self.assertIn(f'{self.own} is still there, so example.org now uses the settings and tokens in it', err)
        self.assertEqual(list(read()['domains']), ['example.com'])
        self.cmail('list', '--domain', 'example.org')
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-org')})
        # The next one is about that file, as without domains.json.
        out, _ = self.cmail(*shlex.split(err.split('run: cmail ')[1]), '--yes')
        self.assertEqual(out, f'Deleted {self.own}. Nothing was changed at Cloudflare.\n')
        self.assertFalse(self.own.exists())

    def test_domains_default_shows_and_changes_the_default_domain(self):
        path, read = self.records(example_org=self.READY, example_com=self.READY)
        several = 'several domains and no default (example.org, example.com); to do without it, run cmail domains default DOMAIN'
        for args in (('domains', 'default'), ('list',)):
            self.assertIn(several, ' '.join(self.cmail(*args, code=3)[1].split()))
        self.assertNotIn('--domain is required', self.cmail('domains', 'default', code=3)[1])  # it does not take the option
        env = self.default.read_bytes()
        self.assertEqual(self.domains('default', 'Example.com'), {'domain': 'example.com', 'changed': True})
        self.assertEqual(self.domains('default'), {'domain': 'example.com', 'changed': False})
        self.assertIn('hello@example.com', self.cmail('list')[0])
        self.assertEqual(self.cmail('domains', 'default', 'example.org')[0], 'The default domain is now example.org.\n')
        self.assertEqual(self.cmail('domains', 'default')[0], 'example.org\n')
        before = path.read_bytes()
        self.assertEqual(self.cmail('domains', 'default', 'example.org')[0], 'The default domain is example.org already.\n')
        self.private(self.own.with_name('file.example.env'), config('file.example', 'token-file'))
        for domain, code, message in (('example.net', 3, 'example.net is not in domains.json; add it first'),
                                      ('file.example', 3, 'only a domain in domains.json can be the default'),
                                      ('../x', 2, 'DOMAIN must be a domain name')):
            self.assertIn(message, ' '.join(self.domains('default', domain, code=code).split()))
        self.assertEqual((path.read_bytes(), self.default.read_bytes()), (before, env))
        self.assertEqual((read()['note'], list(read()['domains'])), ('kept', ['example.org', 'example.com']))
        # It corrects a default that names no domain in the file.
        self.records('gone.example', example_org=self.READY)
        self.assertIn('is not one of its domains', self.domains('default', code=3))
        self.assertEqual(self.domains('default', 'example.org'), {'domain': 'example.org', 'changed': True})
        self.records()
        self.assertIn('domains.json has no domain; add one: cmail domains add DOMAIN', self.domains('default', code=3))
        # A domains.json elsewhere is not the one that this command changes.
        elsewhere = self.home / 'elsewhere/.env'
        self.two_domains(elsewhere)
        err = ' '.join(self.cmail('list', '--config', elsewhere, code=3)[1].split())
        self.assertIn('to do without it, set "default" in the file to one of its domains', err)
        self.assertNotIn('domains default', err)

    def test_domains_default_without_domains_json_names_the_migration(self):
        self.private(self.own, config('example.org', 'token-org'))
        before = self.files()
        for args in ((), ('example.org',)):
            err = ' '.join(self.domains('default', *args, code=3).split())
            self.assertIn('to choose another one, first run cmail config migrate', err)
        self.assertEqual(self.files(), before)
        self.assertFalse(self.default.with_name('domains.json').exists())
        # Not even a fresh start creates domains.json here.
        self.default.unlink()
        self.own.unlink()
        self.own.parent.rmdir()
        self.assertEqual(self.domains('add', 'example.org')['path'], str(self.own))
        self.assertFalse(self.default.with_name('domains.json').exists())
        self.assertFalse(self.calls.exists())

    def test_the_path_of_a_domains_file_works_once_the_file_is_gone(self):
        directory = self.home / 'elsewhere'
        env, old = directory / '.env', directory / 'domains/example.org.env'
        self.private(env, 'CLOUDFLARE_API_TOKEN=token-shared\n')
        self.private(old, config('example.org', 'token-org'))
        store = self.store('example.org', path=directory / 'domains.json')
        ways = ((('--config', old), {}), (('--config', 'elsewhere/domains/example.org.env'), {}),
                ((), {'CMAIL_CONFIG': str(old)}), ((), {'ENV_FILE': str(old)}))

        def check(token, path):
            for args, variables in ways:
                with self.subTest(args=args, env=variables, path=path):
                    out, err = self.cmail('list', *args, env=variables)
                    self.assertIn('hello@example.org', out)
                    self.assertEqual(err, '')
                    self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer ' + token)})
                    self.assertEqual(Path(self.cmail('config', 'path', *args, env=variables)[0].strip()).resolve(), path.resolve())
        check('token-org', old)
        old.unlink()
        check('token-shared', env)
        # The same commands find the domain, and none creates the file again.
        self.assertEqual(self.cmail('config', 'init', '--config', old)[0], f'Configuration already exists: {env}\n')
        out, _ = self.cmail('doctor', '--offline', '--config', old, '--format', 'json', code=3)
        self.assertEqual(json.loads(out)['data']['checks'][0]['message'], 'configuration incomplete')
        self.assertNotIn('has no configuration file', self.cmail(
            'notify', 'done', '--domain', 'example.org', env={'CMAIL_CONFIG': str(old)}, code=3)[1])
        out, _ = self.cmail('setup', '--config', old, '--destination', OWNER, terminal=True)
        self.assertIn('hello@example.org -> owner@example.net', out)
        # An exported DOMAIN and --domain still go before the domain of the path.
        for args, variables in ((('--domain', 'example.com'), {}), ((), {'DOMAIN': 'example.com'})):
            self.assertIn('hello@example.com', self.cmail('list', '--config', old, *args, env=variables)[0])
        self.assertFalse(old.exists())
        # Without the domain in domains.json, the path is that of a missing file again.
        self.private(env, 'CLOUDFLARE_API_TOKEN=token-shared\n')
        self.store('example.net', path=store)
        self.assertEqual(self.cmail('config', 'path', '--config', old)[0], f'{old}\n')
        self.assertIn('example.org is not in domains.json', ' '.join(self.cmail('list', '--config', old, code=3)[1].split()))

    def test_settings_left_in_a_split_env_are_ignored_and_named_once(self):
        self.private(self.default, 'DOMAIN=example.com\nDEST_EMAIL=not-an-email\nNOTIFY_FROM=\nDRY_RUN=1\nCLOUDFLARE_API_TOKEN=token-com\n')
        self.store('example.org')
        warning = f'DOMAIN, DEST_EMAIL, DRY_RUN in {self.default} are ignored: with domains.json beside it, that file is only for tokens'
        for args in ((), ('list',), ('--quiet', 'list'), ('doctor', '--offline'), ('config', 'show'),
                     ('setup', '--dry-run', '--destination', OWNER)):
            with self.subTest(args=args):
                code = 3 if 'doctor' in args else 0
                out, err = self.cmail(*args, '--domain', 'example.org', '--format', 'json', code=code)
                json.loads(out)
                self.assertEqual(err.count('ignored'), 1, err)
                self.assertIn(warning, err)
        self.assertNotIn('token-com', err)
        # DRY_RUN is ignored too, so setup is not only a preview.
        self.assertIn('requires terminal input', self.cmail('setup', '--domain', 'example.org', code=2)[1])
        self.private(self.default, 'ADDRESSES=hello\nCLOUDFLARE_API_TOKEN=token-com\n')
        self.assertIn(f'ADDRESSES in {self.default} is ignored', self.cmail('list', '--domain', 'example.org')[1])
        self.private(self.default, 'DOMAIN=\nCLOUDFLARE_API_TOKEN=token-com\n')
        self.assertEqual(self.cmail('list', '--domain', 'example.org')[1], '')
        self.assertEqual(self.cmail('completion', 'bash')[1], '')

    def split(self, **records):
        """The split layout with a shared token; each record is for the domain name.org."""
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\n')
        domains = {name + '.org': record for name, record in records.items()}
        path = self.default.with_name('domains.json')
        self.private(path, json.dumps({'version': 1, 'domains': domains}))
        return path, lambda name: json.loads(path.read_text())['domains'][name + '.org']

    def test_config_set_saves_to_the_domain_in_the_split_layout(self):
        path, record = self.split(example={'note': 'kept'}, other={'destination': OWNER})
        env = self.default.read_bytes()
        ways = ((('--domain', 'Example.org'), {}, 'a'), (('--config', self.own), {}, 'b'), ((), {'CMAIL_CONFIG': str(self.own)}, 'c'),
                ((), {'DOMAIN': 'example.org'}, 'd'))
        for args, variables, local in ways:
            with self.subTest(args=args, env=variables):
                out, err = self.cmail('config', 'set', 'NOTIFY_FROM', local, *args, env=variables)
                self.assertEqual((out, err), ('Updated NOTIFY_FROM (value hidden).\n', ''))
                self.assertEqual(record('example'), {'note': 'kept', 'notify_from': local})
                shown = json.loads(self.cmail('config', 'show', *args, '--format', 'json', env=variables)[0])['data']['settings']
                self.assertEqual((shown['DOMAIN'], shown['NOTIFY_FROM']), ('example.org', local))
        # An exported DOMAIN never sends a change to another domain than the one in the path or the option.
        for args, local in ((('--config', self.own), 'e'), (('--domain', 'example.org'), 'f')):
            self.cmail('config', 'set', 'NOTIFY_FROM', local, *args, env={'DOMAIN': 'other.org'})
            self.assertEqual(record('example')['notify_from'], local)
        self.assertEqual(record('other'), {'destination': OWNER})
        self.assertMode(path, 0o600)
        before = path.read_bytes()
        for args, message in (
                (('DEST_EMAIL', OWNER), '--domain is required, because domains.json has several domains and no default (example.org, other.org)'),
                (('DEST_EMAIL', OWNER, '--domain', 'new.example'), 'new.example is not in domains.json; nothing was saved; to add it, run cmail --domain new.example setup for that domain'),
                (('DRY_RUN', '1', '--domain', 'example.org'), 'DRY_RUN is not saved in domains.json; nothing was saved — '
                 'for a preview, add --dry-run to a command, such as cmail --domain example.org setup --dry-run'),
                (('DRY_RUN', '1'), 'such as cmail --domain DOMAIN setup --dry-run'),  # it is for no domain
                (('DOMAIN', 'new.example', '--domain', 'example.org'), 'DOMAIN cannot be changed'),
                (('DOMAIN', 'new.example'), 'DOMAIN cannot be changed: domains.json has the settings of each domain; nothing was saved — '
                 'to add a domain, run cmail domains add DOMAIN; to choose the default one, run cmail domains default DOMAIN')):
            with self.subTest(args=args):
                out, err = self.cmail('config', 'set', *args, code=3)
                self.assertEqual(out, '')
                self.assertIn(message, ' '.join(err.split()))
        self.assertEqual((path.read_bytes(), self.default.read_bytes()), (before, env))
        self.assertFalse(self.own.exists())

    def test_config_set_names_a_domains_json_elsewhere_that_cmail_domains_does_not_change(self):
        elsewhere = self.home / 'elsewhere/.env'
        record = self.two_domains(elsewhere)
        _, err = self.cmail('config', 'set', 'DOMAIN', 'new.example', '--config', elsewhere, code=3)
        self.assertNotIn('cmail domains', err)
        self.assertIn('to choose the default one, set "default" in domains.json', ' '.join(err.split()))
        command = f"cmail --config '{elsewhere}' --domain DOMAIN setup"
        self.assertIn(f'to add a domain, run {command};', ' '.join(err.split()))
        self.typed(*shlex.split(command.replace('DOMAIN', 'example.com'))[1:], text=OWNER + '\nhello\n')
        self.assertEqual(record('example.com')['destination'], OWNER)

    KINDS = (('CLOUDFLARE_API_TOKEN', 'token'), ('CF_SENDING_TOKEN', 'sending_token'), ('GDDY_PAT', 'godaddy_token'))

    def set_token(self, key, *args, value='token-new', code=0, env=None):
        result = subprocess.run([str(BIN), 'config', 'set', key, '--stdin', *map(str, args)], input=value + '\n', capture_output=True,
                                text=True, env={**self.env, **(env or {})}, cwd=self.home, timeout=20)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        if value:
            self.assertNotIn(value, result.stdout + result.stderr)
        return result.stdout if code == 0 else ' '.join(result.stderr.split())

    def test_config_set_changes_the_shared_token_or_a_named_one(self):
        for key, field in self.KINDS:
            with self.subTest(key=key):
                path, record = self.split(example={field: 'client', 'note': 'kept'}, other={}, third={})
                env = f'# mine\n{key}=old\n{key}__CLIENT=old-client\n'
                self.private(self.default, env)
                store = path.read_bytes(), path.stat().st_ino
                shared = f'Updated {key} (value hidden).\nIt is the shared token; 2 domains use it: other.org, third.org.\n'
                # An exported DOMAIN is not a domain for the token, whichever one that domain uses.
                for exported in ({}, {'DOMAIN': 'example.org'}, {'DOMAIN': 'other.org'}, {'DOMAIN': 'new.example'}):
                    self.private(self.default, env)
                    self.assertEqual(self.set_token(key, env=exported), shared)
                    self.assertEqual(self.default.read_text(), f"# mine\n{key}__CLIENT=old-client\n{key}='token-new'\n")
                named = f'Updated {key}__CLIENT (value hidden).\nIt is a named token; 1 domain uses it: example.org.\n'
                for args in (('--name', 'client'), ('--domain', 'Example.org'), ('--config', self.own), ('--domain', 'example.org', '--name', 'client')):
                    self.private(self.default, env)
                    self.assertEqual(self.set_token(key, *args), named)
                    self.assertEqual(self.default.read_text(), f"# mine\n{key}=old\n{key}__CLIENT='token-new'\n")
                # domains.json is not even written again: the domains use the same tokens as before.
                self.assertEqual((path.read_bytes(), path.stat().st_ino), store)
                self.assertEqual(self.set_token(key, '--name', 'spare_2'), f'Updated {key}__SPARE_2 (value hidden).\nIt is a named token; no domain uses it yet.\n')
                # With a domain, the name is also assigned to it, and nothing else changes.
                self.assertEqual(self.set_token(key, '--name', 'spare_2', '--domain', 'Other.org', value='token-other'),
                                 f'Updated {key}__SPARE_2 (value hidden).\nIt is a named token; 1 domain uses it: other.org.\n')
                self.assertEqual((record('example'), record('other'), record('third')), ({field: 'client', 'note': 'kept'}, {field: 'spare_2'}, {}))
                self.assertIn(f"{key}__SPARE_2='token-other'\n", self.default.read_text())
                self.assertIn(f'{key}=old\n', self.default.read_text())
                self.assertMode(path, 0o600)
                self.assertMode(self.default, 0o600)

    def test_config_set_never_changes_the_shared_token_for_one_domain(self):
        for shared in ('CF_SENDING_TOKEN=old\n', ''):  # also when none is set: it would be the one for every domain
            for args, name in ((('--domain', 'Example.org'), 'cmail'), (('--config', self.own), f"cmail --config '{self.default}'")):
                with self.subTest(shared=shared, args=args):
                    path, record = self.split(example={}, other={}, third={'sending_token': 'client'})
                    self.private(self.default, shared + 'CF_SENDING_TOKEN__EXAMPLE_ORG=taken\n')
                    before = self.default.read_bytes(), path.read_bytes()
                    err = self.set_token('CF_SENDING_TOKEN', *args, code=3)
                    self.assertIn('example.org uses the shared CF_SENDING_TOKEN, as 1 other domain does; nothing was saved — ', err)
                    self.assertEqual((self.default.read_bytes(), path.read_bytes()), before)
                    # Both choices can be pasted. The name is a new one, because .env has the first choice already.
                    one = f"cmail --config '{self.own}'" if self.own in args else 'cmail'
                    self.paste(f'{one} --domain example.org config set CF_SENDING_TOKEN --name example_org_2 --stdin', err, stdin='token-own')
                    self.assertEqual((record('example'), record('other')), ({'sending_token': 'example_org_2'}, {}))
                    self.assertIn("CF_SENDING_TOKEN__EXAMPLE_ORG_2='token-own'\n", self.default.read_text())
                    self.paste(f'{name} config set CF_SENDING_TOKEN --stdin', err, stdin='token-all')
                    self.assertIn("CF_SENDING_TOKEN='token-all'\n", self.default.read_text())
                    self.assertIn('CF_SENDING_TOKEN__EXAMPLE_ORG=taken\n', self.default.read_text())
        self.split(example={})
        self.assertIn('example.org uses the shared GDDY_PAT; nothing was saved', self.set_token('GDDY_PAT', '--domain', 'example.org', code=3))

    def test_a_token_that_cannot_be_saved_changes_neither_file(self):
        path, _ = self.split(example={}, bad={'token': 'Pasted-Secret'}, other={'token': 'own'}, third={'token': 'own'})
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\nCLOUDFLARE_API_TOKEN__OWN=token-own\n')
        single = self.home / 'single.env'
        self.private(single, config('example.org', 'token-org'))
        before = self.files(), path.read_bytes()
        name = ('--name', 'client')
        for args, value, code, message in (
                ((*name, '--domain', 'new.example'), 'token-x', 3, 'new.example is not in domains.json; nothing was saved; to add it, run'),
                (('--domain', 'new.example'), 'token-x', 3, 'new.example is not in domains.json; nothing was saved'),
                ((*name, '--domain', 'example.org'), '', 3, 'the token for example.org must not be empty; nothing was saved'),
                # Without its named token, no command would work for a domain that uses it.
                (('--domain', 'other.org'), '', 3, 'the token for other.org, third.org must not be empty; nothing was saved'),
                (('--name', 'own'), '', 3, 'the token for other.org, third.org must not be empty; nothing was saved'),
                ((*name, '--domain', 'bad.org'), 'token-x', 3, 'token of bad.org has an invalid value'),
                ((*name, '--config', single), 'token-x', 3, f'{single} is for one domain, so its tokens have no names; nothing was saved — leave out --name'),
                (('--name', 'Pasted-Secret'), 'token-x', 2, '--name takes lowercase letters, digits and _, such as client')):
            with self.subTest(args=args):
                err = self.set_token('CLOUDFLARE_API_TOKEN', *args, value=value, code=code)
                self.assertIn(message, err)
                self.assertNotIn('Pasted-Secret', err)
                self.assertEqual((self.files(), path.read_bytes()), before)
        self.assertIn('--name is only for a token', self.set_token('DEST_EMAIL', *name, value=OWNER, code=2))
        self.default.chmod(0o644)
        self.assertIn('must have mode 600', self.set_token('CLOUDFLARE_API_TOKEN', *name, '--domain', 'example.org', code=3))
        self.default.chmod(0o600)
        self.assertEqual((self.files(), path.read_bytes()), before)

    def test_config_set_clears_the_shared_token_or_a_named_one_that_no_domain_uses(self):
        path, _ = self.split(example={}, other={'token': 'client'})
        key = 'CLOUDFLARE_API_TOKEN'
        self.private(self.default, f'{key}=old\n{key}__CLIENT=old-client\n{key}__SPARE=old-spare\n')
        store = path.read_bytes()
        self.assertEqual(self.set_token(key, value=''), f'Updated {key} (value hidden).\nIt is the shared token; 1 domain uses it: example.org.\n')
        self.assertEqual(self.set_token(key, '--name', 'spare', value=''), f'Updated {key}__SPARE (value hidden).\nIt is a named token; no domain uses it yet.\n')
        self.assertEqual(self.default.read_text(), f"{key}__CLIENT=old-client\n{key}=''\n{key}__SPARE=''\n")
        self.assertEqual(path.read_bytes(), store)

    def test_config_set_says_that_an_empty_value_cleared_a_token(self):
        key = 'CLOUDFLARE_API_TOKEN'
        empty = lambda *args: subprocess.run([str(BIN), 'config', 'set', key, '--stdin', *map(str, args)], input='', capture_output=True,
                                             text=True, env=self.env, cwd=self.home, timeout=20).stderr
        self.assertIn(f'the value was empty, so {key} is cleared\n', empty())
        self.split(example={}, other={})
        self.assertIn(f'so {key} is cleared, and these domains have none now: example.org, other.org\n', empty())
        self.assertEqual(self.cmail('config', 'set', 'NOTIFY_FROM', '', '--domain', 'example.org')[1], '')

    def test_config_show_names_the_token_that_each_kind_uses(self):
        path, _ = self.split(example={'destination': OWNER, 'sending_token': 'client', 'godaddy_token': 'client'}, other={})
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN__CLIENT=token-client\nGDDY_PAT__CLIENT=token-pat\n')
        show = ('config', 'show', '--domain')
        out, _ = self.cmail(*show, 'example.org')
        for line in (f'path\t{self.default}', f'domains_path\t{path}', f'DEST_EMAIL\t{OWNER}', 'CLOUDFLARE_API_TOKEN\tset\tshared',
                     'CF_SENDING_TOKEN\tset\tCF_SENDING_TOKEN__CLIENT', 'GDDY_PAT\tset\tGDDY_PAT__CLIENT'):
            self.assertIn(line, out.splitlines())
        data = json.loads(self.cmail(*show, 'example.org', '--format', 'json')[0])['data']
        client = {'source': 'named', 'name': 'client'}
        self.assertEqual((data['path'], data['domains_path']), (str(self.default), str(path)))
        self.assertEqual(data['secrets'], {key: 'set' for key, _ in self.KINDS})
        self.assertEqual(data['tokens'], {'CLOUDFLARE_API_TOKEN': {'source': 'shared', 'name': None}, 'CF_SENDING_TOKEN': client, 'GDDY_PAT': client})
        # One that is exported goes before both, and a shared one can be empty.
        exported = {'CF_SENDING_TOKEN': 'token-env', 'FORCE_COLOR': '1', 'NO_COLOR': '1', 'COLUMNS': '100'}
        styled, _ = self.cmail(*show, 'example.org', env=exported)
        for text in ('set, shared', 'set, exported', 'set, GDDY_PAT__CLIENT', '.env and domains.json'):
            self.assertIn(text, styled)
        other = self.cmail(*show, 'other.org')[0]
        self.assertIn('CF_SENDING_TOKEN\tempty\tshared\n', other)
        self.assertNotRegex(out + styled + other + json.dumps(data), 'token-(shared|client|pat|env)')
        # A single file has its own tokens, so its output is as it was.
        path.unlink()
        self.private(self.default, config('example.com', 'token-com'))
        self.assertIn('CLOUDFLARE_API_TOKEN\tset\n', self.cmail('config', 'show')[0])
        data = json.loads(self.cmail('config', 'show', '--format', 'json')[0])['data']
        self.assertEqual(set(data), {'path', 'settings', 'secrets'})

    def test_config_path_adds_domains_json_only_as_json(self):
        def paths(*args):
            data = json.loads(self.cmail('config', 'path', *args, '--format', 'json')[0])
            self.assertEqual(data['command'], 'config path')
            return data['data']
        self.assertEqual(paths(), {'path': str(self.default), 'domains_path': None})
        path, _ = self.split(example={}, other={})
        for args in ((), ('--domain', 'example.org'), ('--config', self.own)):
            with self.subTest(args=args):
                self.assertEqual(self.cmail('config', 'path', *args)[0], f'{self.default}\n')
                self.assertEqual(paths(*args), {'path': str(self.default), 'domains_path': str(path)})

    def test_config_init_creates_both_files_on_a_fresh_start(self):
        store = self.default.with_name('domains.json')
        self.default.unlink()
        for args, env, next_domain, saved in (
                ((), {}, 'DOMAIN', {'version': 1}), ((), {'CMAIL_CONFIG': str(self.default)}, 'DOMAIN', {'version': 1}),
                (('--domain', 'Example.org'), {}, 'example.org', {'version': 1, 'domains': {'example.org': {}}, 'default': 'example.org'})):
            with self.subTest(args=args, env=env):
                out, err = self.cmail('config', 'init', *args, env=env)
                self.assertEqual((out, err), (f'Created private configuration: {self.default} and {store}\nNext: cmail setup --domain {next_domain}\n', ''))
                self.assertEqual(json.loads(store.read_text()), saved)
                self.assertTrue(self.default.read_text().startswith('# cmail tokens.'))
                for path in (self.default, store):
                    self.assertMode(path, 0o600)
                before = self.default.read_bytes(), store.read_bytes()
                self.assertIn(f'Configuration already exists: {self.default}\n', self.cmail('config', 'init', *args, env=env)[0])
                self.assertEqual((self.default.read_bytes(), store.read_bytes()), before)
                # The command works once the domain is filled in, and later commands find the domain.
                self.typed(*shlex.split(out.split('Next: ')[1].replace('DOMAIN', 'example.org'))[1:], text=OWNER + '\ntoken-org\n', env=env)
                self.assertIn('hello@example.org', self.cmail('list', env=env)[0])
                self.assertIn("CLOUDFLARE_API_TOKEN='token-org'\n", self.default.read_text())
                self.default.unlink()
                store.unlink()
        # A file with only tokens stays as it is.
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\n')
        self.assertEqual(self.cmail('config', 'init')[0], f'Created private configuration: {store}\nNext: cmail setup --domain DOMAIN\n')
        self.assertEqual(self.default.read_text(), 'CLOUDFLARE_API_TOKEN=token-shared\n')

    def test_config_init_creates_one_full_file_for_a_chosen_path_or_an_older_layout(self):
        store = self.default.with_name('domains.json')
        full = (ROOT / '.env.example').read_text()
        self.default.unlink()
        for path in (self.default, self.home / 'elsewhere/.env', self.home / 'work.env'):
            with self.subTest(path=path):
                self.assertIn(f'Created private configuration: {path}\n', self.cmail('config', 'init', '--config', path)[0])
                self.assertEqual(path.read_text(), full)
                self.assertFalse(path.with_name('domains.json').exists())
        # domains.json would hide these settings.
        self.assertIn('already exists', self.cmail('config', 'init')[0])
        self.default.unlink()
        self.private(self.own, config('example.org', 'token-org'))
        self.assertEqual(self.cmail('config', 'init')[0], f'Created private configuration: {self.default}\nNext: cmail setup\n')
        self.assertEqual(self.default.read_text(), full)
        self.assertFalse(store.exists())

    def test_programs_that_save_two_domains_at_once_lose_nothing(self):
        keys = (('DEST_EMAIL', 'destination', 'me@example.net'), ('NOTIFY_FROM', 'notify_from', 'alerts'),
                ('REGISTRAR', 'registrar', 'godaddy'), ('GDDY_ENV', 'godaddy_env', 'ote'), ('CF_ZONE_ID', 'zone_id', 'e' * 32))
        path, record = self.split(example={}, other={})
        with self.lock(path):  # so that every program is waiting before the first one saves
            started = [self.start('config', 'set', key, value, '--domain', name + '.org')
                       for key, _, value in keys for name in ('example', 'other')]
            time.sleep(0.5)
            self.assertEqual([process.poll() for process in started], [None] * len(started))
        for process in started:
            self.finish(process)
        for name in ('example', 'other'):
            self.assertEqual(record(name), {field: value for _, field, value in keys})

    def test_a_missing_named_token_is_an_error_that_names_it(self):
        self.split(example={'token': 'client'}, other={})
        message = 'CLOUDFLARE_API_TOKEN__CLIENT is not set in .env, and domains.json names it for example.org'
        for args in ((), ('list',), ('status',), ('config', 'check'), ('doctor',), ('setup', '--dry-run'), ('notify', 'done')):
            with self.subTest(args=args):
                self.assertIn(message, ' '.join(self.cmail(*args, '--domain', 'example.org', code=3)[1].split()))
        self.assertEqual(self.tokens(), set())
        self.cmail('config', 'check', '--domain', 'other.org', code=3)  # its own settings are missing, but not a token
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\nCLOUDFLARE_API_TOKEN__CLIENT=token-client\n')
        self.cmail('list', '--domain', 'example.org')
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-client')})

    def test_setup_and_forward_save_to_the_domain_in_the_split_layout(self):
        # Without any domain there, setup asks for the first one, and saves the answers with it.
        path, record = self.split()
        self.typed('setup', '--addresses', 'hello', text=OWNER + '\nExample.org\n')
        self.assertEqual(json.loads(path.read_text()), {'version': 1, 'default': 'example.org', 'domains': {
            'example.org': {'destination': OWNER, 'addresses': ['hello'], 'zone_id': 'c' * 32}}})
        path, record = self.split(other={'destination': 'other@example.net', 'zone_id': 'e' * 32})
        other, env = record('other'), self.default.read_bytes()
        out, err = self.cmail('setup', '--domain', 'Example.org', '--destination', OWNER, '--addresses', 'hello', terminal=True)
        self.assertIn('hello@example.org -> owner@example.net', out)
        self.assertNotIn('ignored', err)
        saved = {'destination': OWNER, 'addresses': ['hello'], 'zone_id': 'c' * 32}
        self.assertEqual(record('example'), saved)
        self.cmail('forward', 'hello', '--save', 'new@example.org', '--domain', 'example.org', terminal=True)
        self.assertEqual(record('example'), {**saved, 'saved_inboxes': {'hello@example.org': [OWNER, 'new@example.org']}})
        self.assertEqual((record('other'), self.default.read_bytes()), (other, env))
        # A .env that setup creates holds only tokens too.
        self.default.unlink()
        err = self.cmail('setup', '--domain', 'example.org', terminal=True, env={'CLOUDFLARE_API_TOKEN': 'token-new'})[1]
        self.assertNotIn('ignored', err)
        self.assertEqual(self.cmail('list', '--domain', 'example.org')[1], '')
        self.assertIn("CLOUDFLARE_API_TOKEN='token-new'\n", self.default.read_text())
        self.assertNotRegex(self.default.read_text(), r'(?m)^(DOMAIN|DEST_EMAIL|ADDRESSES|REGISTRAR|GDDY_ENV)=')

    NEW = 'new@example.net'

    def ways(self, elsewhere):
        """Each way to choose example.org in the split layout: arguments, environment, and how messages then name cmail."""
        by_name = 'cmail --domain example.org'
        return ((('--domain', 'Example.org'), {}, by_name), ((), {'DOMAIN': 'example.org'}, by_name),
                (('--config', self.own), {}, f"cmail --config '{self.own}' --domain example.org"),
                ((), {'CMAIL_CONFIG': str(self.own)}, by_name),
                (('--config', elsewhere, '--domain', 'example.org'), {}, f"cmail --config '{elsewhere}' --domain example.org"))

    def two_domains(self, env, **example):
        """The split layout at `env`, whose rule for hello@example.org can forward to NEW; a way to read a record."""
        zone = 'c' * 32
        rules, inboxes = f'/zones/{zone}/email/routing/rules', f"/accounts/{'d' * 32}/email/routing/addresses?per_page=50&page=1"
        rule = self.cloudflare('example.org', zone)[rules + '?per_page=50&page=1']['result'][0]
        changed = {'success': True, 'result': {**rule, 'actions': [{'type': 'forward', 'value': [self.NEW]}]}}
        verified = [{'email': email, 'verified': '2026-01-01T00:00:00Z'} for email in (OWNER, self.NEW)]
        self.responses.write_text(json.dumps({**self.fixtures, f'PUT {rules}/r1': changed, f'{rules}/r1': changed,
                                              inboxes: {'success': True, 'result': verified}}))
        self.private(env, 'CLOUDFLARE_API_TOKEN=token-shared\n')
        store = env.with_name('domains.json')
        domains = {'example.org': example, 'other.org': {'destination': OWNER, 'addresses': ['hello']}}
        self.private(store, json.dumps({'version': 1, 'domains': domains}))
        return lambda name: json.loads(store.read_text())['domains'][name]

    def paste(self, command, text, stdin=None, env=None, code=0):
        """Run `command` as printed in `text`: with `stdin` on a pipe, else at a terminal where y is typed."""
        self.assertIn(command, ' '.join(text.split()))
        name, *args = shlex.split(command)
        self.assertEqual(name, 'cmail')
        if stdin is None:
            return self.typed(*args, text='y\n', env=env, code=code)
        result = subprocess.run([str(BIN), *args], input=stdin, capture_output=True, text=True, env={**self.env, **(env or {})},
                                cwd=self.home, timeout=20)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        return result.stdout, result.stderr

    def assertNamesTheDomain(self, text):
        # The shared token is not for one domain.
        text = re.sub(r'cmail config set (CLOUDFLARE_API_TOKEN|CF_SENDING_TOKEN|GDDY_PAT) --stdin', '', text)
        self.assertNotRegex(text, r'cmail (setup|status|list|config|forward|send-as|sending|notify|doctor)\b(?! --help)')

    def test_forward_changes_the_inbox_of_the_right_domain_in_the_split_layout(self):
        elsewhere = self.home / 'elsewhere/.env'
        for args, variables, _ in self.ways(elsewhere):
            with self.subTest(args=args, env=variables):
                env = elsewhere if elsewhere in args else self.default
                record = self.two_domains(env, destination=OWNER, addresses=['hello'])
                other, tokens = record('other.org'), env.read_bytes()
                _, err = self.typed('forward', 'hello', '--destination', self.NEW, *args, text='y\n', env=variables)
                self.assertIn(f'saved DEST_EMAIL={self.NEW}: every configured address now forwards there', err)
                self.assertEqual(record('example.org'), {'destination': self.NEW, 'addresses': ['hello']})
                self.assertEqual((record('other.org'), env.read_bytes()), (other, tokens))

    def test_suggested_commands_work_as_printed_in_the_split_layout(self):
        elsewhere = self.home / 'elsewhere/.env'
        for args, variables, cmail in self.ways(elsewhere):
            with self.subTest(args=args, env=variables):
                env = elsewhere if elsewhere in args else self.default
                record = self.two_domains(env, destination=OWNER, addresses=['hello'])
                other = record('other.org')
                out, err = self.typed('forward', 'hello', '--save', self.NEW, *args, env=variables)
                self.assertNamesTheDomain(out + err)
                self.assertIn(f'Switch with: {cmail} forward hello@example.org\n', out)  # the domain once
                self.paste(f'{cmail} forward hello@example.org', out, env=variables)
                self.assertEqual(record('example.org')['destination'], self.NEW)
                _, err = self.cmail('notify', 'done', *args, env=variables, code=3)
                self.assertNamesTheDomain(err)
                # The shared token is for no domain, and the path of a domain's file would be for that one.
                old_path = self.own in args or str(self.own) in variables.values()
                shared = f"cmail --config '{env}'" if old_path or elsewhere in args else 'cmail'
                self.paste(f'{shared} config set CF_SENDING_TOKEN --stdin', err, stdin='token-send\n', env=variables)
                self.assertIn("CF_SENDING_TOKEN='token-send'\n", env.read_text())
                if '--domain' not in args:
                    continue  # the other commands take the same name for cmail
                out, err = self.typed('send-as', *args, env=variables)
                self.assertNamesTheDomain(out + err)
                self.assertIn(f'({cmail} status shows the saved state)', out)
                # The fixture's rule still forwards to the first inbox, so setup stops and says how to go on.
                out, err = self.typed('setup', *args, env=variables, code=1)
                self.assertNamesTheDomain(out + err)
                self.paste(f'{cmail} send-as', err, env=variables)
                self.paste(f'{cmail} config set DEST_EMAIL {OWNER}', f'{cmail} config set DEST_EMAIL {OWNER}', env=variables)
                self.assertIn(f'{cmail} send-as\n', self.paste(f'{cmail} setup', err, env=variables)[0])
                self.assertEqual(record('other.org'), other)
                env.unlink()
                out, _ = self.cmail('doctor', '--offline', *args, '--format', 'json', env=variables, code=3)
                self.assertEqual(json.loads(out)['data']['checks'][0]['next'], f'Run {cmail} config init.')
                self.assertIn(f'Next: {cmail} setup\n', self.paste(f'{cmail} config init', out, env=variables)[0])

    def test_a_stopped_setup_names_the_domain_in_the_split_layout(self):
        record = self.two_domains(self.default)
        _, err = self.typed('setup', '--domain', 'example.org', code=1)
        self.assertNamesTheDomain(err)
        self.assertNotIn('set DOMAIN', err)
        self.assertIn('when re-running cmail --domain example.org setup', err)
        self.assertIn('Use cmail --domain example.org status to inspect', err)
        command = 'cmail --domain example.org setup --destination EMAIL --addresses LIST'
        self.assertIn(command, err)
        self.typed(*shlex.split(command.replace('EMAIL', OWNER).replace('LIST', 'hello'))[1:])
        self.assertEqual(record('example.org'), {'destination': OWNER, 'addresses': ['hello'], 'zone_id': 'c' * 32})
        # Without a domain, the user fills it in.
        out, _ = self.cmail('config', 'check', '--format', 'json', code=3)
        self.assertIn('rerun cmail --domain DOMAIN config check', json.loads(out)['data']['checks'][0]['next'])

    def test_hints_after_a_refused_request_name_the_domain(self):
        limited = {'_status': 429, 'success': False, 'errors': [{'code': 971}]}
        self.responses.write_text(json.dumps({**self.fixtures, '/zones?name=example.org': limited}))
        commands = (('status',), ('list',), ('setup', '--dry-run'), ('forward', 'hello'))
        def check(cmail):
            for args in commands:
                with self.subTest(args=args, cmail=cmail):
                    _, err = self.typed(*args, '--domain', 'example.org', code=1)
                    self.assertIn(f'wait before rerunning {cmail} setup\n', err)
            _, err = self.typed('notify', '--stdin', '--domain', 'example.org', code=2)
            self.assertIn(f'such as: echo done | {cmail} notify --stdin\n', err)
        self.private(self.own, self.ORG)
        check(f"cmail --config '{self.own}'")
        self.own.unlink()
        self.split(example={'destination': OWNER, 'addresses': ['hello']})
        check('cmail --domain example.org')
        self.assertIn("echo done | cmail --config 'x.env' notify --stdin\n", self.typed('notify', '--stdin', '--config', 'x.env', code=2)[1])

    def test_the_send_as_guide_names_the_domains_own_file(self):
        self.private(self.own, self.ORG)
        cmail = f"cmail --config '{self.own}'"
        out, _ = self.typed('send-as', '--domain', 'example.org')
        self.assertIn(f'pending steps with {cmail} setup, then\n', out)
        self.assertIn(f'({cmail} status shows the saved state)', out)
        out, _ = self.typed('send-as')  # the default file needs no option
        self.assertIn('pending steps with cmail setup, then\n', out)

    def test_an_unconfigured_domain_is_added_before_an_inbox_is_saved(self):
        self.two_domains(self.default)
        store = self.store('other.org')
        before = store.read_bytes()
        cmail = 'cmail --domain example.org'
        _, err = self.typed('forward', 'hello', '--save', self.NEW, '--domain', 'example.org', code=3)
        self.assertIn(f'to save an inbox, add example.org to {store} with {cmail} setup\n', err)
        self.assertEqual(self.tokens(), set())
        _, err = self.typed('forward', 'hello', '--domain', 'example.org', code=2)
        self.assertNamesTheDomain(err)
        self.assertIn(f'To save one, add example.org to {store} with {cmail} setup, then run: {cmail} forward', err)
        self.assertEqual(store.read_bytes(), before)
        self.typed(*shlex.split(f'{cmail} setup')[1:], text=OWNER + '\nhello\n')
        self.typed(*shlex.split(f'{cmail} forward hello@example.org --save {self.NEW}')[1:])
        saved = json.loads(store.read_text())['domains']
        self.assertEqual(saved['example.org']['saved_inboxes'], {'hello@example.org': [OWNER, self.NEW]})
        self.assertEqual(saved['other.org'], {})

    def test_the_question_about_dmarc_names_the_domain(self):
        self.two_domains(self.default, destination=OWNER, addresses=['hello'], zone_id='c' * 32)
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN=token-send\n')
        self.answer(**{self.SENDING_LIST: {'success': True, 'result': []}})
        for args, variables, cmail in self.ways(self.default):
            with self.subTest(args=args, env=variables):
                out, err = self.typed('sending', 'enable', *args, text='n\nn\n', env=variables, code=1)
                self.assertNamesTheDomain(out + err)
                self.assertIn(f'from Gmail ({cmail} send-as) or any other service?', ' '.join(err.split()))
                self.assertIn('hello@example.org', self.paste(f'{cmail} send-as', err, env=variables)[0])

    def test_the_question_about_dmarc_names_the_single_file(self):
        chosen = self.home / 'chosen.env'
        sending = lambda domain, zone: config(domain, 'token-main') + f'CF_ZONE_ID={zone * 32}\nCF_SENDING_TOKEN=token-send\n'
        self.private(self.default, sending('example.com', 'a'))
        self.private(self.own, sending('example.org', 'c'))
        self.private(chosen, sending('example.org', 'c'))
        empty = {'success': True, 'result': []}
        self.answer(**{self.SENDING_LIST: empty, self.SENDING_LIST.replace('c' * 32, 'a' * 32): empty})
        for args, domain, cmail in (((), 'example.com', 'cmail'), (('--config', chosen), 'example.org', f"cmail --config '{chosen}'"),
                                    (('--domain', 'example.org'), 'example.org', f"cmail --config '{self.own}'")):
            with self.subTest(args=args):
                _, err = self.typed('sending', 'enable', *args, text='n\nn\n', code=1)
                self.assertIn(f'Do you send as @{domain} from Gmail ({cmail} send-as) or any other service?', ' '.join(err.split()))
                self.assertIn(f'hello@{domain}', self.paste(f'{cmail} send-as', err)[0])

    def test_doctor_without_a_domain_suggests_a_command_that_works(self):
        elsewhere = self.home / 'elsewhere/.env'
        chosen = f"cmail --config '{elsewhere}'"
        for args, variables, cmail in (((), {}, 'cmail'), (('--domain', 'bad'), {}, 'cmail'), ((), {'DOMAIN': 'bad'}, 'cmail'),
                                       (('--config', elsewhere), {}, chosen), ((), {'CMAIL_CONFIG': str(elsewhere)}, chosen),
                                       *self.ways(elsewhere)):
            with self.subTest(args=args, env=variables):
                env, other = self.default, elsewhere
                if elsewhere in args or str(elsewhere) in variables.values():
                    env, other = other, env
                self.two_domains(env, destination=OWNER)
                env.unlink()
                other.unlink(missing_ok=True)
                out, _ = self.cmail('doctor', '--offline', *args, '--format', 'json', env=variables, code=3)
                self.assertEqual(json.loads(out)['data']['checks'][0]['next'], f'Run {cmail} config init.')
                out, _ = self.paste(f'{cmail} config init', out, env=variables)
                self.assertIn(f'Created private configuration: {env}\n', out)
                self.assertEqual((env.exists(), other.exists()), (True, False))

    def test_notify_works_once_setup_has_added_the_domain(self):
        self.two_domains(self.default)
        cmail = 'cmail --domain example.org'
        separate = 'CF_SENDING_TOKEN must be a separate sending-only token, not CLOUDFLARE_API_TOKEN'
        set_token = self.SET_SENDING
        # The sending token, and the problem and the next step once the domain is in domains.json.
        for token, problem in (
                ('', f'CF_SENDING_TOKEN is not set — run {cmail} sending enable in a terminal, or set it with {set_token}\n'),
                ('token-shared', f'{separate} — create one with only Email Sending · Edit and set it with {set_token}\n')):
            with self.subTest(token=token):
                self.unconfigured(token)
                self.add_example_org(self.cmail('notify', 'done', '--domain', 'example.org', code=3)[1])
                _, err = self.cmail('notify', 'done', '--domain', 'example.org', code=3)
                self.assertIn(problem, err)
                self.paste(set_token, err, stdin='token-send\n')
                self.assertIn("CF_SENDING_TOKEN='token-send'\n", self.default.read_text())
        # A configured domain without an inbox keeps its hint.
        self.store('example.org')
        _, err = self.cmail('notify', 'done', '--domain', 'example.org', code=3)
        self.assertIn(f'no recipient — pass --to EMAIL, or set DEST_EMAIL ({cmail} config set DEST_EMAIL EMAIL)\n', err)

    def test_a_domain_that_is_not_in_domains_json(self):
        self.two_domains(self.default)
        path = self.default.with_name('domains.json')
        self.private(path, json.dumps({'version': 1, 'default': 'other.org', 'domains': {'other.org': {}}}))
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN=token-send\n')
        before = self.files(), path.read_bytes()
        message = 'example.org is not in domains.json — run cmail --domain example.org setup first'
        ways = ((('--domain', 'Example.org'), {}), ((), {'DOMAIN': 'example.org'}))
        for args in (('notify', 'done', '--to', OWNER, '--from', 'hello'), ('sending', 'enable'), ('sending', 'enable', '--dry-run'),
                     ('send-as',), ('config', 'show'), ('config', 'show', '--format', 'json')):
            for option, env in ways:
                with self.subTest(args=args, env=env):
                    out, err = self.typed(*args, *option, env=env, code=3)
                    self.assertEqual(out, '')
                    self.assertIn(message, err)
        # These show the problem among their checks, also as JSON.
        for args in (('doctor',), ('config', 'check')):
            for option, env in ways:
                with self.subTest(args=args, env=env):
                    out, err = self.cmail(*args, *option, '--format', 'json', env=env, code=3)
                    self.assertEqual(json.loads(out)['data']['checks'][0]['state'], 'fail')
                    self.assertIn(message, err)
        self.assertIn('to add it, run cmail --domain example.org setup for that domain',
                      ' '.join(self.cmail('config', 'set', 'DEST_EMAIL', OWNER, '--domain', 'example.org', code=3)[1].split()))
        self.assertEqual(self.cmail('config', 'init', '--domain', 'example.org')[0],
                         f'Configuration already exists: {self.default}\nNext: cmail --domain example.org setup\n')
        self.assertFalse(self.calls.exists())
        self.assertEqual(self.tokens(), set())
        # The shared token can read the zone and change a rule there.
        for option, env in ways:
            for args in (('status',), ('list',), ()):
                with self.subTest(args=args, env=env):
                    self.assertIn('hello@example.org', self.cmail(*args, *option, env=env)[0])
            with self.subTest(args='forward', env=env):
                self.typed('forward', 'hello', '--destination', self.NEW, *option, env=env, text='y\n')
                self.assertIn(f"PUT /zones/{'c' * 32}/email/routing/rules/r1", self.calls.read_text())
                self.calls.unlink()
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-shared')})
        self.assertEqual((self.files(), path.read_bytes()), before)
        # Setup says that it adds the domain.
        note = f'example.org is not in {path} yet; setup adds it'
        self.assertIn(note, self.cmail('setup', '--dry-run', '--domain', 'example.org', '--destination', OWNER)[1])
        _, err = self.typed('setup', '--domain', 'example.org', '--destination', self.NEW, '--addresses', 'hello', code=1)
        self.assertIn(note, err)
        self.assertNotIn('is not in', self.cmail('setup', '--dry-run', '--domain', 'example.org')[1])

    def choose(self, default=None, *domains):
        """The split layout with these domains, each with its own zone, and this default."""
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\n')
        path = self.default.with_name('domains.json')
        zones = {'example.com': 'a' * 32, 'example.org': 'c' * 32}
        records = {domain: {'destination': OWNER, 'addresses': ['hello'], 'zone_id': zones[domain]} for domain in domains}
        self.private(path, json.dumps({'version': 1, **({'default': default} if default else {}), 'domains': records}))
        return path

    def test_commands_use_the_default_or_the_only_domain(self):
        read = (('status',), ('list',), ())
        both = ('example.com', 'example.org')
        for default, domains, domain in (('Example.org', both, 'example.org'), ('example.com', both, 'example.com'),
                                         (None, both[1:], 'example.org'), ('example.org', both[1:], 'example.org')):
            for env in ({}, {'DOMAIN': ''}):
                with self.subTest(default=default, domains=domains, env=env):
                    path = self.choose(default, *domains)
                    for args in read:
                        out, err = self.cmail(*args, env=env)
                        self.assertIn('hello@' + domain, out)
                        self.assertEqual(err, '')
                    self.assertIn('hello@' + domain, self.typed('send-as', env=env)[0])
                    self.assertIn(f'run cmail --domain {domain} sending enable in a terminal, or set it with {self.SET_SENDING}\n',
                                  self.cmail('notify', 'hi', env=env, code=3)[1])
                    self.assertIn(f'\nhello@{domain}\tready\t', self.cmail('setup', '--dry-run', env=env)[0])
                    self.assertIn(f'cf-bounce.{domain} ', self.cmail('sending', 'enable', '--dry-run', env=env)[0])
                    self.cmail('doctor', '--offline', env=env)
                    self.cmail('config', 'check', env=env)
                    self.assertIn(f'DOMAIN\t{domain}\n', self.cmail('config', 'show', env=env)[0])
                    self.cmail('config', 'set', 'NOTIFY_FROM', 'alerts', env=env)
                    self.typed('forward', 'hello', '--save', self.NEW, env=env)
                    saved = json.loads(path.read_text())['domains']
                    self.assertEqual([name for name in saved if saved[name].get('notify_from')], [domain])
                    self.assertEqual([name for name in saved if saved[name].get('saved_inboxes')], [domain])

    def test_an_option_a_variable_and_a_path_go_before_the_default_domain(self):
        self.choose('example.com', 'example.com', 'example.org')
        for args, env in ((('--domain', 'example.org'), {}), ((), {'DOMAIN': 'example.org'}), (('--config', self.own), {}),
                          (('--config', self.own), {'DOMAIN': ''}), (('--domain', 'example.org'), {'DOMAIN': 'example.com'})):
            with self.subTest(args=args, env=env):
                self.assertIn('hello@example.org', self.cmail('list', *args, env=env)[0])
        # A domain that is not valid is an error, never the default domain.
        for args, env in ((('--domain', 'bad'), {}), ((), {'DOMAIN': 'bad'})):
            for command in (('list',), ('status',), ('notify', 'hi'), ('config', 'show')):
                with self.subTest(args=args, env=env, command=command):
                    out, err = self.cmail(*command, *args, env=env, code=3)
                    self.assertEqual(out, '')
                    self.assertIn('DOMAIN has an invalid value', err)

    def test_several_domains_without_a_default_are_listed(self):
        path = self.choose(None, 'example.com', 'example.org')
        before = path.read_bytes(), self.default.read_bytes()
        message = '--domain is required, because domains.json has several domains and no default (example.com, example.org)'
        for args in ((), ('list',), ('list', '--format', 'json'), ('status',), ('forward', 'hello'), ('setup',), ('setup', '--dry-run'),
                     ('send-as',), ('sending', 'enable', '--dry-run'), ('notify', 'hi'), ('config', 'show'),
                     ('config', 'set', 'NOTIFY_FROM', 'alerts')):
            with self.subTest(args=args):
                out, err = self.typed(*args, code=3)
                self.assertEqual(out, '')
                self.assertIn(message, ' '.join(err.split()))
        for args in (('doctor',), ('config', 'check')):
            with self.subTest(args=args):
                out, err = self.cmail(*args, '--format', 'json', code=3)
                check = json.loads(out)['data']['checks'][0]
                self.assertEqual(check['state'], 'fail')
                self.assertIn('cmail --domain DOMAIN config check', check['next'])
                self.assertIn(message, ' '.join(err.split()))
        self.assertFalse(self.calls.exists())
        self.assertEqual((path.read_bytes(), self.default.read_bytes()), before)
        # These are not for one domain.
        self.assertEqual(self.cmail('config', 'path')[0], f'{self.default}\n')
        self.assertEqual(self.cmail('config', 'init')[0], f'Configuration already exists: {self.default}\n')
        self.cmail('domains', 'list')
        self.cmail('completion', 'bash')
        # A default that is not one of the domains is an error too, unless a domain is given.
        self.choose('example.net', 'example.org')
        self.assertIn('"default" is not one of its domains', self.cmail('list', code=3)[1])
        self.assertIn('hello@example.org', self.cmail('list', '--domain', 'example.org')[0])

    def test_a_token_that_is_set_without_a_domain_is_the_shared_one(self):
        path = self.choose('example.org', 'example.com', 'example.org')
        text = json.loads(path.read_text())
        text['domains']['example.org']['token'] = 'client'
        for default in ('example.org', ''):
            with self.subTest(default=default):
                self.private(path, json.dumps({**text, 'default': default}))
                self.private(self.default, 'CLOUDFLARE_API_TOKEN=old\nCLOUDFLARE_API_TOKEN__CLIENT=token-client\n')
                self.paste('cmail config set CLOUDFLARE_API_TOKEN --stdin', 'cmail config set CLOUDFLARE_API_TOKEN --stdin', stdin='new')
                self.assertEqual(self.default.read_text(), "CLOUDFLARE_API_TOKEN__CLIENT=token-client\nCLOUDFLARE_API_TOKEN='new'\n")

    def test_an_exported_domain_never_lends_its_zone_id_to_another_domain(self):
        com, org = 'a' * 32, 'c' * 32
        exported = {'DOMAIN': 'example.com', 'CF_ZONE_ID': com}
        def zones(*args, env):
            self.calls.unlink(missing_ok=True)
            self.assertIn('hello@', self.cmail('list', *args, env=env)[0])
            return set(re.findall(r'/zones/(\w{32})', self.calls.read_text()))
        single = self.home / 'single.env'
        def split():
            self.choose('example.org', 'example.com', 'example.org')
        def own_file():
            self.private(self.own, config('example.org', 'token-org'))
        def no_file():
            self.own.unlink()
        for layout, prepare, option in (('own file', own_file, ('--domain', 'example.org')), ('no file', no_file, ('--domain', 'example.org')),
                                        ('split', split, ('--domain', 'example.org'))):
            with self.subTest(layout=layout):
                prepare()
                self.assertEqual(zones(*option, env=exported), {org})
                self.assertEqual(zones(env=exported), {com})
                # The zone ID saved for the default domain is not used for the exported one either.
                self.assertEqual(zones(env={'DOMAIN': 'example.com'}), {com})
        self.private(single, config('example.org', 'token-org') + f'CF_ZONE_ID={org}\n')
        self.assertEqual(zones('--config', single, '--domain', 'example.org', env=exported), {org})
        self.assertEqual(zones('--config', single, env={'DOMAIN': 'example.com'}), {com})

    def test_an_exported_zone_id_of_another_domain_is_named(self):
        self.choose('example.com', 'example.com', 'example.org')
        exported = {'CF_ZONE_ID': 'a' * 32}
        told = 'unset CF_ZONE_ID, which is exported and used for this domain, or check '
        for args in (('list',), ('status',), ('forward', 'hello', '--destination', 'new@example.net')):
            with self.subTest(args=args):
                self.assertIn(told, self.typed(*args, '--domain', 'example.org', env=exported, code=1)[1])
        self.assertIn('hello@example.com', self.cmail('list', env=exported)[0])

    def told(self):
        return (f'setup is for example.org, because DOMAIN is exported; {self.default} is for example.com, and its inbox, addresses, registrar '
                'and zone ID stay as they are: those for example.org are used in this run only and not saved — to set up example.com, unset DOMAIN\n')

    def test_setup_of_an_exported_domain_keeps_its_answers_out_of_another_domains_file(self):
        com = config('example.com', 'token-com') + f"REGISTRAR=manual\nCF_ZONE_ID={'a' * 32}\n"
        self.answer(**{f"/accounts/{'d' * 32}/email/routing/addresses?per_page=50&page=1": {'success': True, 'result': [
            {'email': self.NEW, 'verified': '2026-01-01T00:00:00Z'}]}, f"POST /zones/{'c' * 32}/email/routing/rules": {'success': True, 'result': {}}})
        given = ('--destination', self.NEW, '--addresses', 'sales,info', '--registrar', 'manual')
        no_inbox = com.replace(OWNER, '')
        for text, args, typed in ((com, given, ''), (com, given[:4], ''), (no_inbox, given[2:], self.NEW + '\n')):
            with self.subTest(text=text, args=args):
                self.private(self.default, text)
                before = self.files()
                out, err = self.typed('setup', *args, text=typed + '\x04', env={'DOMAIN': 'example.org'})
                self.assertIn(self.told(), err)
                # This run uses them all the same.
                self.assertIn(f'sales@example.org -> {self.NEW}\n', out)
                self.assertEqual(self.files(), before)
        # A run that stops has saved nothing either.
        self.private(self.default, com)
        self.answer(**{'/zones?name=example.org': self.LIMITED})
        _, err = self.typed('setup', *given, env={'DOMAIN': 'example.org'}, code=1)
        self.assertIn(self.told(), err)
        self.assertEqual(self.default.read_text(), com)

    def test_a_second_domain_leaves_the_first_and_the_default_alone(self):
        options = ('--domain', 'example.org', '--destination', self.NEW, '--addresses', 'info', '--registrar', 'manual')
        new = {'destination': self.NEW, 'addresses': ['info'], 'registrar': 'manual'}
        self.answer(**{'/zones?name=example.org': self.LIMITED})  # it stops once the answers are saved
        for default, domains, kept in (('example.com', ('example.com',), 'example.com'), (None, ('example.com',), 'example.com'),
                                       (None, ('example.com', 'example.net'), None), (None, (), 'example.org')):
            with self.subTest(default=default, domains=domains):
                self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\n')
                store = self.default.with_name('domains.json')
                records = {domain: {'destination': OWNER, 'addresses': ['hello'], 'note': domain} for domain in domains}
                self.private(store, json.dumps({'version': 1, **({'default': default} if default else {}), 'domains': records}))
                before = self.default.read_bytes()
                self.typed('setup', *options, code=1)
                saved = json.loads(store.read_text())
                self.assertEqual((saved['domains'], saved.get('default')), ({**records, 'example.org': new}, kept))
                self.assertEqual(self.default.read_bytes(), before)

    def test_setup_of_an_exported_domain_keeps_its_zone_id_out_of_another_domains_file(self):
        told = self.told()
        for zone in ('', f"CF_ZONE_ID={'a' * 32}\n"):
            for args in ((), ('--quiet',), ('--dry-run',)):
                with self.subTest(zone=zone, args=args):
                    self.private(self.default, config('example.com', 'token-com') + zone)
                    before = self.files()
                    out, err = self.cmail('setup', *args, env={'DOMAIN': 'example.org'}, terminal=True)
                    self.assertIn(told, err)
                    self.assertIn('hello@example.org', out)  # the later steps have the zone ID that is not saved
                    self.assertEqual(self.files(), before)
                    self.assertIn('hello@example.com', self.cmail('list')[0])
        # The same domain in the file and the variable: nothing to tell, and the zone ID is saved.
        self.private(self.default, config('Example.com', 'token-com'))
        _, err = self.cmail('setup', env={'DOMAIN': 'example.COM'}, terminal=True)
        self.assertNotIn('is exported', err)
        self.assertEqual(self.default.read_text(), config('Example.com', 'token-com') + f"CF_ZONE_ID='{'a' * 32}'\n")

    def test_setup_of_an_exported_domain_names_it_in_a_file_without_one(self):
        com, org = (config(domain, 'token-com') for domain in ('example.com', 'example.org'))
        for text in (com.replace('example.com', ''), com.replace('DOMAIN=example.com\n', ''),
                     com.replace('example.com', '') + f"CF_ZONE_ID={'a' * 32}\n"):
            with self.subTest(text=text):
                self.private(self.default, text)
                _, err = self.cmail('setup', env={'DOMAIN': 'Example.org'}, terminal=True)
                self.assertNotIn('is exported', err)
                saved = self.default.read_text()
                self.assertEqual(sorted(saved.replace("'", '').splitlines()), sorted((org + f"CF_ZONE_ID={'c' * 32}").splitlines()))
                self.assertIn('hello@example.org', self.cmail('list')[0])
                self.assertIn('hello@example.com', self.cmail('list', env={'DOMAIN': 'example.com'})[0])

    def test_exported_variables_that_replace_what_is_saved_for_a_domain_are_named(self):
        store = self.choose('example.com', 'example.com', 'example.org')
        replaced = 'DOMAIN is exported, so example.org is used instead of example.com; unset it, or choose with --domain'
        env = {'CLOUDFLARE_API_TOKEN': 'token-env', 'DEST_EMAIL': 'env@example.net', 'REGISTRAR': 'godaddy', 'DRY_RUN': '1'}
        for args in (('list',), ('--quiet', 'status'), ('config', 'show')):
            for option, domain in (((), {}), (('--domain', 'example.org'), {}), ((), {'DOMAIN': 'example.org'})):
                with self.subTest(args=args, option=option, domain=domain):
                    _, err = self.cmail(*args, *option, env={**env, **domain})
                    self.assertIn(f'DEST_EMAIL, CLOUDFLARE_API_TOKEN are exported and used instead of the value in {self.default} and {store}; '
                                  'unset them to use those files alone', err)
                    self.assertEqual(replaced in err, bool(domain), err)
                    self.assertNotIn('token-env', err)
        self.assertIn(f'CLOUDFLARE_API_TOKEN is exported and used instead of the value in {self.default}; unset it to use that file alone',
                      self.cmail('list', env={'CLOUDFLARE_API_TOKEN': 'token-env'})[1])
        self.assertIn(f'DEST_EMAIL is exported and used instead of the value in {store};', self.cmail('list', env={'DEST_EMAIL': 'env@example.net'})[1])
        # Nothing is replaced, or the command does not use it.
        for args, exported in ((('list',), {'DOMAIN': 'Example.com', 'DEST_EMAIL': OWNER, 'NOTIFY_FROM': 'x', 'DRY_RUN': '1'}),
                               (('list', '--domain', 'example.com'), {'DOMAIN': 'example.org', 'CF_ZONE_ID': 'c' * 32}),
                               (('config', 'set', 'NOTIFY_FROM', 'x'), env), (('config', 'path'), env)):
            with self.subTest(args=args):
                self.assertEqual(self.cmail(*args, env=exported)[1], '')

    def unconfigured(self, sending='', **answers):
        """The split layout without example.org, with this sending token and these Cloudflare answers."""
        self.store('other.org')
        self.private(self.default, f'CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN={sending}\n')
        self.answer(**answers)

    def add_example_org(self, text, code=0, then='hello'):
        """Run the setup that `text` must suggest instead of a config set, which would be refused; `then` is typed
        after the inbox."""
        self.assertNotIn('config set', text)
        self.assertIn('is not in domains.json', ' '.join(text.split()))
        self.assertIn('cmail --domain example.org setup first', ' '.join(text.split()))
        out, err = self.typed('--domain', 'example.org', 'setup', text=f'{OWNER}\n{then}\n', code=code)
        self.assertIn('example.org', json.loads(self.default.with_name('domains.json').read_text())['domains'])
        return out + err

    SET_SENDING = 'cmail config set CF_SENDING_TOKEN --stdin'  # the shared one, which --domain does not change

    def test_a_rejected_sending_token_can_be_replaced_once_the_domain_is_added(self):
        self.unconfigured('token-send', **{'POST /accounts/' + 'd' * 32 + '/email/sending/send': self.REJECTED,
                                           self.SENDING_LIST: self.REJECTED})
        notify = ('notify', 'done', '--to', OWNER, '--from', 'hello', '--domain', 'example.org')
        self.add_example_org(self.cmail(*notify, code=3)[1])
        _, err = self.cmail(*notify, code=1)
        self.assertIn('sending token rejected', err)
        self.paste(self.SET_SENDING, err, stdin='token-new\n')

    def test_sending_enable_works_once_setup_has_added_the_domain(self):
        enable = ('sending', 'enable', '--domain', 'example.org')
        for args in (enable, (*enable, '--dry-run')):
            with self.subTest(args=args):
                self.unconfigured('token-shared')
                self.add_example_org(self.typed(*args, code=3)[1])
                _, err = self.typed(*args, code=3)
                self.assertIn('not CLOUDFLARE_API_TOKEN', err)
                self.paste(self.SET_SENDING, err, stdin='token-send\n')
        # The plan without a token.
        self.unconfigured()
        self.store('example.org')
        out, _ = self.cmail(*enable, '--dry-run', '--format', 'json')
        token = next(row for row in json.loads(out)['data']['actions'] if row['name'] == 'token')
        self.assertEqual(token['message'], 'CF_SENDING_TOKEN is not set.')
        self.paste(self.SET_SENDING, token['next'], stdin='token-send\n')
        # A domain with a sending token of its own is named, also the only one without --domain.
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN__CLIENT=token-shared\n')
        self.private(self.default.with_name('domains.json'), json.dumps({'version': 1, 'domains': {'other.org': {'sending_token': 'client'}}}))
        _, err = self.cmail('sending', 'enable', '--dry-run', code=3)
        self.paste('cmail --domain other.org config set CF_SENDING_TOKEN --stdin', err, stdin='token-send\n')
        self.assertEqual(self.default.read_text(), "CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN__CLIENT='token-send'\n")

    LACKS_ACCESS = {'_status': 403, 'success': False, 'errors': [{'code': 10102, 'message': 'no permission'}]}
    ENABLED = {'success': True, 'result': [{'tag': 't1', 'name': 'example.org', 'enabled': True}]}
    ENABLE = ('sending', 'enable', '--domain', 'example.org')

    def shared_sending(self, *lists):
        """The split layout where two domains use one sending token and each list of example.org's subdomains gives the
        next answer; a way to read a record."""
        record = self.two_domains(self.default, **self.READY, zone_id='c' * 32)
        self.private(self.default, 'CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN=send-shared\n')
        self.answer(**{self.SENDING_LIST: {'_sequence': lists}})
        return record

    def configured(self):
        """The files beside the default one, and what they hold."""
        return {path.name: path.read_bytes() for path in self.default.parent.iterdir()}

    def sending_tokens(self):
        """The credentials that the sending requests since the last call carried, in order."""
        lines = [line.split() for line in self.auth.read_text().splitlines()] if self.auth.exists() else []
        self.auth.unlink(missing_ok=True)
        return [token for _, path, token in lines if '/email/sending/' in path]

    def test_sending_enable_uses_the_shared_token_without_asking_for_one(self):
        self.shared_sending(self.ENABLED)
        before = self.configured()
        out, err = self.typed(*self.ENABLE, text='\x04')  # which ends the input of a question
        self.assertEqual(out, 'sending already enabled for example.org\n')
        for question in ('paste Cloudflare sending token', 'What do you want to do?', 'replace CF_SENDING_TOKEN'):
            self.assertNotIn(question, err)
        self.assertEqual(self.sending_tokens(), [FixtureServer.auth_hash('Bearer send-shared')])
        self.assertEqual(self.configured(), before)

    def test_a_refused_sending_token_can_be_widened_or_replaced_for_one_domain(self):
        shared, new = (FixtureServer.auth_hash('Bearer send-' + name) for name in ('shared', 'new'))
        lacks, enabled = self.LACKS_ACCESS, self.ENABLED
        record = self.shared_sending(lacks, lacks, enabled, lacks, enabled)
        before = self.configured()
        # Without an answer nothing changes.
        _, err = self.typed(*self.ENABLE, code=1)
        for text in ('1) Check again, once the token has access to example.org\n', '2) Use another token for example.org only\n',
                     'Cloudflare refused CF_SENDING_TOKEN for example.org. What do you want to do? [1-2]',
                     'to give CF_SENDING_TOKEN access to example.org, edit the token at https://dash.cloudflare.com/profile/api-tokens',
                     'nothing was changed at Cloudflare — run cmail --domain example.org sending enable in an interactive terminal'):
            self.assertIn(text, err)
        self.assertNamesTheDomain(err)
        # Check again, once the same token has access.
        self.sending_tokens()
        out, _ = self.typed(*self.ENABLE, text='1\n')
        self.assertIn('sending already enabled for example.org', out)
        self.assertEqual((self.sending_tokens(), self.configured()), ([shared, shared], before))
        # Another token, which is only for this domain.
        out, err = self.typed(*self.ENABLE, text='2\nsend-new\n\x04')
        self.assertIn('sending already enabled for example.org', out)
        self.assertNotIn('send-new', out + err)
        self.assertNotIn('replace CF_SENDING_TOKEN', err)
        self.assertEqual(self.sending_tokens(), [shared, new, new])
        self.assertEqual(record('example.org')['sending_token'], 'example_org')
        self.assertNotIn('sending_token', record('other.org'))
        self.assertEqual(self.default.read_text(), 'CLOUDFLARE_API_TOKEN=token-shared\nCF_SENDING_TOKEN=send-shared\n'
                                                   "CF_SENDING_TOKEN__EXAMPLE_ORG='send-new'\n")

    def test_a_pasted_sending_token_replaces_the_shared_one_only_after_a_yes(self):
        # The exported empty value hides the saved token, so that sending enable asks for one.
        for answer, shared, own in (('n', 'send-shared', 'send-new'), ('', 'send-shared', 'send-new'), ('y', 'send-new', None)):
            with self.subTest(answer=answer):
                record = self.shared_sending(self.ENABLED)
                _, err = self.typed(*self.ENABLE, text=f'send-new\n{answer}\n', env={'CF_SENDING_TOKEN': ''})
                self.assertIn('replace CF_SENDING_TOKEN with the new token? 2 domains use it: example.org, other.org. '
                              'The new token needs access to each of them. '
                              'No keeps that token and saves the new one for example.org only', err)
                self.assertIn('later commands use the exported CF_SENDING_TOKEN instead of', ' '.join(err.split()))
                self.assertEqual(record('example.org').get('sending_token'), 'example_org' if own else None)
                saved = self.default.read_text().replace("'", '')
                self.assertIn(f'CF_SENDING_TOKEN={shared}\n', saved)
                self.assertEqual(f'CF_SENDING_TOKEN__EXAMPLE_ORG={own}\n' in saved, own is not None)

    def test_a_refused_new_sending_token_is_not_saved(self):
        self.shared_sending(self.LACKS_ACCESS)
        before = self.configured()
        _, err = self.typed(*self.ENABLE, text='2\nsend-bad\n\n', code=1)
        self.assertIn('no other token was given, so nothing was changed at Cloudflare', err)
        self.assertNotIn('send-bad', err)
        self.assertEqual(self.configured(), before)

    def test_notify_never_uses_the_named_sending_token_of_another_domain(self):
        zones = {'example.com': 'a' * 32, 'example.org': 'c' * 32}
        for domain, zone in zones.items():
            enabled = {'success': True, 'result': [{'tag': 't1', 'name': domain, 'enabled': True}]}
            sent = {'message_id': 'm1', 'delivered': [OWNER], 'permanent_bounces': [], 'queued': [], 'suppressed_recipients': []}
            self.answer(**{f'/zones/{zone}/email/sending/subdomains?per_page=50&page=1': enabled,
                           f"POST /accounts/{chr(ord(zone[0]) + 1) * 32}/email/sending/send": {'success': True, 'result': sent}})
        main, com, org = 'CLOUDFLARE_API_TOKEN=token-shared\n', 'CF_SENDING_TOKEN__COM=send-com\n', 'CF_SENDING_TOKEN__ORG=send-org\n'
        ready = {domain: {**self.READY, 'zone_id': zone} for domain, zone in zones.items()}
        def configure(tokens, **names):
            named = {'example_' + end: {**ready['example.' + end], **({'sending_token': name} if name else {})} for end, name in names.items()}
            self.records(tokens=main + tokens, **named)
            self.sending_tokens()
        configure('CF_SENDING_TOKEN=send-shared\n' + com + org, com='com', org='org')
        for domain in zones:
            with self.subTest(domain=domain):
                self.assertIn('sent (message_id m1)', self.cmail('notify', 'done', '--domain', domain)[0])
                token = FixtureServer.auth_hash('Bearer send-' + domain.split('.')[1])
                self.assertEqual(set(self.sending_tokens()), {token})
        # Without a token of its own, or with one that is missing, nothing is sent.
        for tokens, name, problem in ((com, None, 'CF_SENDING_TOKEN is not set'),
                                      ('CF_SENDING_TOKEN=send-shared\n' + com, 'org', 'CF_SENDING_TOKEN__ORG is not set in .env')):
            with self.subTest(problem=problem):
                configure(tokens, com='com', org=name)
                self.assertIn(problem, ' '.join(self.cmail('notify', 'done', '--domain', 'example.org', code=3)[1].split()))
                self.assertEqual(self.sending_tokens(), [])

    def test_a_setup_preview_for_an_unconfigured_domain_says_to_add_it_before_the_account(self):
        forbidden = {'_status': 403, 'success': False, 'errors': [{'code': 9109, 'message': 'forbidden'}]}
        self.unconfigured(**{'/zones?name=example.org': {'success': True, 'result': []}, '/accounts': forbidden})
        preview = ('setup', '--dry-run', '--domain', 'example.org', '--destination', OWNER, '--addresses', 'hello')
        out, err = self.cmail(*preview, code=1)
        # The real setup adds the domain, stops at the same answer once told to create the zone, and its command works.
        shown = self.add_example_org(out + err, code=1, then='1')
        self.assertIn('Cloudflare did not list the accounts with CLOUDFLARE_API_TOKEN. Its Account Resources must include', shown)
        command = 'cmail --domain example.org config set CF_ACCOUNT_ID <32-character account ID>\n'
        self.assertIn(command, shown)
        self.assertIn(command, ''.join(self.cmail(*preview, code=1)))
        self.cmail(*shlex.split(command.replace('<32-character account ID>', 'd' * 32))[1:])
        saved = json.loads(self.default.with_name('domains.json').read_text())['domains']['example.org']
        self.assertEqual(saved['account_id'], 'd' * 32)

    NO_ZONE = {'success': True, 'result': []}
    FORBIDDEN = {'_status': 403, 'success': False, 'errors': [{'code': 9109, 'message': 'forbidden'}]}
    SETUP = ('setup', '--domain', 'example.org')
    CHOICES = ('add the domain to Cloudflare, check again after giving the token access to it, or use another token for it')

    def looked_up(self, *lookups, **example):
        """The split layout where each lookup of the zone of example.org gives the next answer; a way to read a record."""
        record = self.two_domains(self.default, **{'destination': OWNER, 'addresses': ['hello'], **example})
        self.fixtures['/accounts'] = {'success': True, 'result': [{'id': 'd' * 32}]}
        self.fixtures['POST /zones'] = {'success': True, 'result': {'id': 'c' * 32}}
        self.answer(**{'/zones?name=example.org': {'_sequence': lookups}})
        return record

    def test_setup_uses_the_shared_token_without_asking_for_one(self):
        self.two_domains(self.default, destination=OWNER, addresses=['hello'])
        before = self.default.read_bytes()
        _, err = self.typed(*self.SETUP)
        self.assertNotIn('paste Cloudflare API token', err)
        self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-shared')})
        self.assertEqual(self.default.read_bytes(), before)

    def test_setup_offers_three_choices_when_the_token_cannot_see_the_domain(self):
        found = self.fixtures['/zones?name=example.org']
        shared, new = (FixtureServer.auth_hash('Bearer token-' + name) for name in ('shared', 'new'))
        record = self.looked_up(self.NO_ZONE, self.FORBIDDEN, found, self.NO_ZONE, found, self.NO_ZONE)
        before = self.default.read_bytes()
        created = lambda: self.calls.read_text().count('POST /zones \n')
        # Without an answer nothing is created.
        _, err = self.typed(*self.SETUP, text='\n', code=1)
        for text in ('1) Add example.org to Cloudflare\n', '2) Check again, after giving the token access to example.org\n',
                     '3) Use another token for example.org\n', 'nothing was created at Cloudflare', self.CHOICES):
            self.assertIn(text, err)
        self.assertNamesTheDomain(err)
        self.assertNotIn('zone_id', record('example.org'))
        # Check again. A token that may not read zones cannot see the domain either.
        _, err = self.typed(*self.SETUP, text='2\n')
        self.assertIn('grant Zone > Zone > Read', err)
        self.assertIn('Cloudflare refused this request with CLOUDFLARE_API_TOKEN\n', err)
        self.assertEqual((self.tokens(), self.default.read_bytes(), created()), ({shared}, before, 0))
        # Another token, which is only for this domain.
        _, err = self.typed(*self.SETUP, text='3\ntoken-new\nn\n')
        self.assertNotIn('token-new', err)
        self.assertEqual((self.tokens(), created()), ({shared, new}, 0))
        self.assertEqual(record('example.org')['token'], 'example_org')
        self.assertUsesTokens(new, shared)
        # Add the domain.
        self.typed(*self.SETUP, text='1\n')
        self.assertEqual((self.tokens(), created()), ({new}, 1))

    def assertUsesTokens(self, example, other):
        """The tokens that later commands send for example.org and for the other domain."""
        self.tokens()
        self.cmail('list', '--domain', 'example.org')
        self.assertEqual(self.tokens(), {example})
        self.cmail('status', '--domain', 'other.org', code=1)  # Cloudflare has nothing for it here
        self.assertEqual(self.tokens(), {other})

    def test_a_new_token_replaces_the_shared_one_only_after_a_yes(self):
        found = self.fixtures['/zones?name=example.org']
        shared, new = (FixtureServer.auth_hash('Bearer token-' + name) for name in ('shared', 'new'))
        answers = (('n', shared), ('', shared), ('y', new))
        lookups = [self.NO_ZONE, found] * len(answers)
        for answer, other in answers:
            with self.subTest(answer=answer):
                record = self.looked_up(*lookups)
                _, err = self.typed(*self.SETUP, text=f'3\ntoken-new\n{answer}\n')
                self.assertIn('replace CLOUDFLARE_API_TOKEN with the new token? 2 domains use it: example.org, other.org. '
                              'The new token needs access to each of them. '
                              'No keeps that token and saves the new one for example.org only', err)
                self.assertEqual(record('example.org').get('token'), None if other == new else 'example_org')
                self.assertUsesTokens(new, other)

    def test_a_rejected_new_token_leaves_the_saved_ones_alone(self):
        record = self.looked_up(self.NO_ZONE)
        active = self.fixtures['/user/tokens/verify']
        rejected = {'_status': 401, 'success': False, 'errors': [{'code': 1000, 'message': 'Invalid API Token'}]}
        self.answer(**{'/user/tokens/verify': {'_sequence': [active, rejected]}})
        before = self.default.read_bytes()
        _, err = self.typed(*self.SETUP, text='3\ntoken-new\n', code=1)
        self.assertIn('token rejected: the new token is not saved, and the tokens in .env stay as they are. '
                      'Run cmail --domain example.org setup again with an active API token', err)
        self.assertNotIn('replace CLOUDFLARE_API_TOKEN', err)
        self.assertNotIn('token-new', err)
        self.assertNamesTheDomain(err)
        self.assertEqual((self.default.read_bytes(), record('example.org').get('token')), (before, None))

    def test_an_exported_token_never_replaces_a_saved_one(self):
        exported = {'CLOUDFLARE_API_TOKEN': 'token-env'}
        for example, tokens in (({}, 'CLOUDFLARE_API_TOKEN=token-shared\n'),
                                ({'token': 'client'}, 'CLOUDFLARE_API_TOKEN=token-shared\nCLOUDFLARE_API_TOKEN__CLIENT=token-client\n'),
                                ({'token': 'client'}, 'CLOUDFLARE_API_TOKEN=token-shared\n')):
            with self.subTest(tokens=tokens, example=example):
                record = self.two_domains(self.default, destination=OWNER, addresses=['hello'], **example)
                self.private(self.default, tokens)
                self.tokens()
                _, err = self.typed(*self.SETUP, env=exported)
                self.assertIn('This run uses the exported CLOUDFLARE_API_TOKEN. It is not saved', err)
                self.assertNotIn('saved to .env', err)
                self.assertEqual(self.tokens(), {FixtureServer.auth_hash('Bearer token-env')})
                self.assertEqual(self.default.read_text(), tokens)
                self.assertEqual(record('example.org').get('token'), example.get('token'))

    def test_a_refused_step_of_setup_names_the_token_and_the_permission(self):
        zone, account = '/zones/' + 'c' * 32, '/accounts/' + 'd' * 32
        steps = ((zone + '/email/routing', 'Zone > Zone Settings > Edit'),
                 (zone + '/email/routing/rules?per_page=50&page=1', 'Zone > Email Routing Rules > Edit'),
                 (account + '/email/routing/addresses?per_page=50&page=1', 'Account > Email Routing Addresses > Edit'))
        named = 'CLOUDFLARE_API_TOKEN__CLIENT'
        def single():
            self.default.with_name('domains.json').unlink()
            self.private(self.default, config('example.org', 'token-org'))
        def split(**example):
            self.two_domains(self.default, destination=OWNER, addresses=['hello'], **example)
            self.private(self.default, f'CLOUDFLARE_API_TOKEN=token-shared\n{named}=token-client\n')
        for path, permission in steps:
            for prepare, env, name in ((split, {}, 'CLOUDFLARE_API_TOKEN'), (lambda: split(token='client'), {}, named),
                                       (split, {'CLOUDFLARE_API_TOKEN': 'token-env'}, 'the exported CLOUDFLARE_API_TOKEN'),
                                       (single, {}, 'CLOUDFLARE_API_TOKEN')):
                with self.subTest(path=path, name=name):
                    prepare()
                    self.responses.write_text(json.dumps({**self.fixtures, path: self.FORBIDDEN}))
                    _, err = self.typed(*self.SETUP, env=env, code=1)
                    self.assertIn(permission, err)
                    self.assertIn(f'Cloudflare refused this request with {name}\n', err)
                    self.assertNotRegex(err, 'token-(shared|client|env|org)')

    def test_setup_without_a_terminal_changes_nothing_and_explains_the_choices(self):
        self.looked_up(self.NO_ZONE)
        for layout in ('split', 'fresh'):
            with self.subTest(layout=layout):
                if layout == 'fresh':
                    self.default.with_name('domains.json').unlink()
                before = self.everything()
                out, err = self.cmail(*self.SETUP, code=2)
                self.assertEqual(out, '')
                for text in ('setup requires terminal input; nothing was created', self.CHOICES, 'setup --dry-run'):
                    self.assertIn(text, ' '.join(err.split()))
                self.assertEqual(self.everything(), before)
        self.assertFalse(self.calls.exists())
        # A single file has no such question.
        self.private(self.default, config('example.org', 'token-org'))
        self.assertNotIn(self.CHOICES, self.cmail('setup', code=2)[1])

    LIMITED = {'_status': 429, 'success': False, 'errors': [{'code': 971}]}

    def shell(self, command, shown, text='y\n', stdin=None, env=None, code=0):
        """Run `command`, which `shown` must have on one line, through a shell as if it was pasted."""
        self.assertIn(command, shown)
        script = 'cmail() { "$CMAIL_BIN" "$@"; }; ' + command
        env = {**self.env, **(env or {}), 'CMAIL_BIN': str(BIN)}
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        os.write(master, text.encode())
        source = {'stdin': slave} if stdin is None else {'input': stdin}
        result = subprocess.run(['/bin/sh', '-c', script], capture_output=True, text=True, env=env, cwd=self.home, timeout=20, **source)
        os.close(slave)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        return result.stdout, result.stderr

    @contextlib.contextmanager
    def changes_only(self, path):
        """Of all the files in the home directory, the commands run here change this one, and only this one."""
        state = lambda: {p: p.read_bytes() for p in self.home.rglob('*') if p.is_file() and p.name not in
                         ('calls', 'auth', 'responses.json', 'dns-calls')}
        before = state()
        yield
        after = state()
        self.assertEqual([p for p in {**before, **after} if before.get(p) != after.get(p)], [path])

    def chosen_files(self):
        """Files to choose with --config, and how messages then name cmail."""
        for name in ('chosen.env', "my files/it's; $(touch pwned) `id` \"x\" & #1 *.env"):
            path = self.home / name
            yield path, 'cmail --config ' + "'" + str(path).replace("'", "'\\''") + "'"
        yield Path('-relative file.env'), "cmail --config='-relative file.env'"

    def test_suggested_commands_act_on_the_chosen_file(self):
        self.answer(**{self.SENDING_LIST: {'success': True, 'result': []}})
        for path, cmail in self.chosen_files():
            with self.subTest(path=path):
                file = self.home / path
                chosen = f'--config={path}'
                self.private(file, config('example.org', 'token-org').replace(OWNER, ''))
                self.assertNamesTheDomain(cmail)
                # setup stops, and says how to set the inbox, to go on and to look.
                _, err = self.typed('setup', chosen, code=1)
                self.assertNamesTheDomain(err)
                self.assertIn(f'ADDRESSES with {cmail} config set (', err)
                with self.changes_only(file):
                    self.shell(f'{cmail} config set DEST_EMAIL {OWNER}', f'{cmail} config set DEST_EMAIL {OWNER}')
                self.assertIn('hello@example.org', self.shell(f'{cmail} status', err)[0])
                with self.changes_only(file):
                    out, err = self.shell(f'{cmail} setup', err)
                self.assertNamesTheDomain(out + err)
                self.assertIn("CF_ZONE_ID='" + 'c' * 32 + "'\n", file.read_text())
                out, err = self.shell(f'{cmail} send-as', out)
                self.assertNamesTheDomain(out + err)
                self.assertIn(f'({cmail} status shows the saved state)', out)
                # notify asks for a token; config set saves it in this file, and sending enable reads it.
                _, err = self.cmail('notify', 'hi', chosen, code=3)
                self.assertNamesTheDomain(err)
                with self.changes_only(file):
                    self.shell(f'{cmail} config set CF_SENDING_TOKEN --stdin', err, stdin='token-send\n')
                self.assertIn("CF_SENDING_TOKEN='token-send'\n", file.read_text())
                _, shown = self.shell(f'{cmail} sending enable', err, text='n\nn\n', code=1)
                self.assertNamesTheDomain(shown)
                self.shell(f'{cmail} send-as', shown)
                self.assertNotIn('CF_SENDING_TOKEN is not set', self.cmail('notify', 'hi', chosen, code=1)[1])
                file.unlink()
        self.assertFalse(list(self.home.rglob('pwned')))

    def test_check_rows_name_the_chosen_file(self):
        for path, cmail in self.chosen_files():
            with self.subTest(path=path):
                file, chosen = self.home / path, f'--config={path}'
                row = lambda *args, code=3: self.cmail(*args, chosen, code=code)[0]
                # A row is one line of fields, in which a quoted ' has no backslash.
                named = cmail.replace("'\\''", "'\"'\"'")
                out = row('doctor', '--offline')
                with self.changes_only(file):
                    out, _ = self.shell(f'{named} config init', out)
                self.assertEqual(out, f'Created private configuration: {file if path.is_absolute() else self.home.resolve() / path}\nNext: {cmail} setup\n')
                for args in (('doctor', '--offline'), ('config', 'check')):
                    self.shell(f'{named} config check', row(*args), code=3)
                self.private(file, config('example.org', 'token-org'))
                self.shell(f'{named} setup --dry-run', row('config', 'check', code=0))
                out = row('sending', 'enable', '--dry-run', code=0)
                self.assertIn(f'Run {named} setup first.', out)
                self.assertIn(f'Run {named} sending enable in a terminal', out)
                with self.changes_only(file):
                    self.shell(f'{named} config set CF_SENDING_TOKEN --stdin', out, stdin='token-send\n')
                file.unlink()

    def test_a_terminal_shows_each_command_for_a_chosen_file_on_one_line(self):
        path = self.home / 'a directory with a long name/and a file with a long name too.env'
        cmail = f"cmail --config '{path}'"
        self.private(path, config('example.org', '').replace(OWNER, ''))
        styled = {'FORCE_COLOR': '1', 'COLUMNS': '80'}
        plain = lambda text: re.sub(r'\x1b\[[0-9;]*m', '', text)
        out, _ = self.cmail('config', 'check', '--config', path, env=styled, code=3)
        self.shell(f'{cmail} config check', plain(out), code=3)
        self.private(path, config('example.org', 'token-org'))
        _, err = self.cmail('notify', 'hi', '--config', path, env=styled, code=3)
        with self.changes_only(path):
            self.shell(f'{cmail} config set CF_SENDING_TOKEN --stdin', plain(err), stdin='token-send\n')
        # Lines for the default file break where they always did, however it was chosen.
        _, err = self.typed('forward', 'nobody', '--destination', OWNER, '--config', self.default, env=styled, code=1)
        self.assertIn('Create it first: add nobody to ADDRESSES and run cmail\n', plain(err))
        _, err = self.cmail('notify', 'hi', env=styled, code=3)
        self.assertIn('run cmail sending enable in a terminal,\n', plain(err))
        self.assertTrue(all(len(line) <= 80 for line in plain(err).splitlines()), err)
        # But a command for it is whole too when it needs --config, because the environment names another one.
        named = {**styled, 'CMAIL_CONFIG': str(path)}
        _, err = self.cmail('notify', 'hi', '--config', self.default, env=named, code=3)
        with self.changes_only(self.default):
            self.shell(f"cmail --config '{self.default}' config set CF_SENDING_TOKEN --stdin", plain(err), stdin='token-send\n', env=named)
        # A command that names only the domain is whole too, also when the domain is long.
        for domain, columns in (('example.org', '60'), ('a-long-name-of-a-domain.' * 3 + 'example.org', '80')):
            with self.subTest(domain=domain):
                narrow = {**styled, 'COLUMNS': columns}
                own = self.own.with_name(domain + '.env')
                out, _ = self.cmail('doctor', '--offline', '--domain', domain, env=narrow, code=3)
                with self.changes_only(own):
                    self.shell(f'cmail config init --domain {domain}', plain(out))
        # The box for the default file is all there is, with its own domain or without one.
        self.private(self.default, config('example.com', 'token-com') + 'not an assignment\n')
        for args in ((), ('--domain', 'example.com')):
            out, _ = self.cmail('config', 'check', *args, env={**styled, 'COLUMNS': '60'}, code=3)
            self.assertNotIn('stderr, then rerun', plain(out))
            self.assertTrue(plain(out).endswith('╯\n'), out)

    def test_suggested_commands_act_on_the_file_that_the_environment_chooses(self):
        chosen, elsewhere = self.home / 'chosen.env', self.home / 'elsewhere/.env'
        self.two_domains(elsewhere, destination=OWNER, addresses=['hello'])
        # The file as it was given, also when that is a relative path; then the split layout.
        ways = ((str(chosen), chosen, ()), (str(elsewhere), elsewhere, ('--domain', 'example.org')), ('chosen.env', chosen, ()),
                (str(self.own), self.own, ('--domain', 'example.org')))
        for name, some in (('CMAIL_CONFIG', ways), ('ENV_FILE', ways[:2])):
            for value, file, args in some:
                cmail = f"cmail --config '{value}'" + (' --domain example.org' if file == elsewhere else '')
                for later in ({}, {name: value}):  # the variable was for one command, or is still exported
                    with self.subTest(name=name, value=value, args=args, later=later):
                        text = 'CLOUDFLARE_API_TOKEN=token-shared\n' if file == elsewhere else config('example.org', 'token-org')
                        self.private(file, text)
                        _, err = self.cmail('notify', 'hi', *args, env={name: value}, code=3)
                        with self.changes_only(file):  # the shared token in the split layout, for no domain
                            self.shell(f"cmail --config '{value}' config set CF_SENDING_TOKEN --stdin", err, stdin='token-send\n', env=later)
                        self.assertNotIn('CF_SENDING_TOKEN is not set', self.cmail('notify', 'hi', *args, env={name: value}, code=1)[1])
                        out, _ = self.typed('send-as', *args, env={name: value})
                        self.assertIn('hello@example.org -> ', self.shell(f'{cmail} setup', out, env=later)[0])
                        file.unlink()
                        out, _ = self.cmail('doctor', '--offline', *args, env={name: value}, code=3)
                        missing = cmail + (' --domain example.org' if args and file != elsewhere else '')
                        with self.changes_only(file):
                            self.shell(f'{missing} config init', out, env=later)
                        file.unlink()

    def test_a_variable_that_names_the_default_file_changes_no_message(self):
        self.answer(**{'/zones?name=example.com': self.LIMITED})
        commands = (('notify', 'hi'), ('config', 'check'), ('doctor', '--offline'), ('forward', 'hello'), ('send-as',), ('config', 'init'))
        def shown(args, env):
            master, slave = pty.openpty()
            os.write(master, b'\n' * 9)
            result = subprocess.run([str(BIN), *args], stdin=slave, capture_output=True, text=True, env={**self.env, **env},
                                    cwd=self.home, timeout=20)
            os.close(master)  # first, or closing the other end waits for what was typed
            os.close(slave)
            return result.stdout, result.stderr, result.returncode
        def same(*options):
            for args in commands:
                with self.subTest(args=args, options=options):
                    missing, results = not self.default.exists(), []
                    for env in ({}, {'CMAIL_CONFIG': str(self.default)}, {'ENV_FILE': str(self.default)}):
                        results.append(shown((*args, *options), env))
                        if missing:
                            self.default.unlink(missing_ok=True)
                            self.default.with_name('domains.json').unlink(missing_ok=True)
                    self.assertEqual(results, results[:1] * 3)
                    self.assertNotIn('--config ', ''.join(results[0][:2]))
        same()
        same('--domain', 'example.com')
        self.private(self.default, config('example.com', 'token-com') + 'not an assignment\n')
        same()
        self.default.unlink()
        same()
        same('--domain', 'example.com')
        self.two_domains(self.default, destination=OWNER, addresses=['hello'])
        same('--domain', 'example.org')
        # For a domain that would have another file without the variable, the default file must be named.
        self.default.with_name('domains.json').unlink()
        self.private(self.default, config('example.com', 'token-com'))
        _, err = self.cmail('notify', 'hi', '--domain', 'example.org', env={'ENV_FILE': str(self.default)}, code=3)
        with self.changes_only(self.default):
            self.shell(f"cmail --config '{self.default}' config set CF_SENDING_TOKEN --stdin", err, stdin='token-send\n')

    def test_the_default_file_is_checked_again_without_its_domain(self):
        broken = 'not an assignment\n'
        def shown(cmail, domain, env=None):
            """Every kind of message that names cmail for this domain; the one of config check."""
            out, _ = self.cmail('config', 'check', '--domain', domain, env=env, code=3)
            self.assertIn(f'then rerun {cmail} config check.\n', out)
            self.assertIn(f'Run {cmail} config check.\n', self.cmail('doctor', '--offline', '--domain', domain, env=env, code=3)[0])
            self.assertIn(f'echo done | {cmail} notify --stdin\n', self.typed('notify', '--stdin', '--domain', domain, env=env, code=2)[1])
            self.assertIn(f'rerun {cmail} setup. Use {cmail} status', self.typed('setup', '--domain', domain, env=env, code=3)[1])
            return out
        for name, text, mode in (('mode', '', 0o644), ('malformed', broken, 0o600), ('both', broken, 0o640)):
            with self.subTest(name=name):
                # The file is for this domain, as far as the line in it tells.
                self.private(self.default, config('example.com', 'token-com') + text)
                self.default.chmod(mode)
                out = shown('cmail', 'example.com')
                shown('cmail --domain example.com', 'example.com', env={'DOMAIN': 'example.org'})
                # It is for another domain, for none yet, or for one that cannot be told.
                other = shown('cmail --domain example.org', 'example.org')
                self.private(self.default, config('example.com', 'token-com'))
                self.shell('cmail config check', out)
                self.private(self.own, config('example.org', 'token-org'))
                self.shell('cmail --domain example.org config check', other)
                self.own.unlink()
                for domains in ('DOMAIN=\n', '', 'DOMAIN=example.org\nDOMAIN=example.com\n', 'DOMAIN=$(touch pwned)\n'):
                    self.private(self.default, config('', 'token-org').replace('DOMAIN=\n', domains) + text + broken)
                    self.default.chmod(mode)
                    out = shown('cmail --domain example.org', 'example.org')
                    self.assertNotIn('pwned', out)
                self.private(self.default, config('', 'token-org'))
                self.shell('cmail --domain example.org config check', out)
        # A file that is missing tells no domain either, and the settings can be exported.
        self.default.unlink()
        exported = {'DEST_EMAIL': OWNER, 'ADDRESSES': 'hello', 'CLOUDFLARE_API_TOKEN': 'token-env', 'GDDY_ENV': 'prod'}
        out, _ = self.cmail('config', 'check', '--domain', 'example.org', code=3)
        self.assertIn('Run cmail config init --domain example.org.\n', self.cmail('doctor', '--offline', '--domain', 'example.org', code=3)[0])
        self.shell('cmail --domain example.org config check', out, env=exported)
        # A file that can be read and is for no domain yet, as config init makes it, is ready for this one only.
        self.private(self.default, 'DOMAIN=\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=token-org\n')
        out, _ = self.cmail('config', 'check', '--domain', 'example.org', code=3)
        shown, _ = self.cmail('doctor', '--offline', '--domain', 'example.org', code=3)
        self.assertIn('Run cmail --domain example.org config check.\n', shown)
        with self.default.open('a') as file:
            file.write(f'DEST_EMAIL={OWNER}\n')
        self.shell('cmail --domain example.org config check', out)

    def test_a_chosen_file_of_another_domain(self):
        chosen = self.home / 'chosen.env'
        self.private(chosen, config('example.com', 'token-chosen'))
        args, cmail = ('--domain', 'example.org', '--config', chosen), f"cmail --config '{chosen}'"
        # A setting goes in the file, where config set refuses another domain than the file's.
        _, err = self.cmail('notify', 'hi', *args, code=3)
        self.assertIn(f'run {cmail} --domain example.org sending enable in a terminal', err)
        with self.changes_only(chosen):
            self.shell(f'{cmail} config set CF_SENDING_TOKEN --stdin', err, stdin='token-send\n')
        # Every other command is for the domain. Once setup has saved it there, the file says it all.
        self.answer(**{'/zones?name=example.org': self.LIMITED})
        _, err = self.cmail('status', *args, code=1)
        self.answer(**self.cloudflare('example.org', 'c' * 32))
        with self.changes_only(chosen):
            out, _ = self.shell(f'{cmail} --domain example.org setup', err)
        self.assertIn('hello@example.org -> ' + OWNER, out)
        self.assertIn(f'optional: {cmail} send-as\n', out)
        self.assertIn("DOMAIN='example.org'\n", chosen.read_text())

    def test_a_domains_own_file_chosen_by_path_and_domain(self):
        self.private(self.own, config('example.org', 'token-org'))
        cmail = f"cmail --config '{self.own}'"
        for args in (('--domain', 'example.org', '--config', self.own), ('--config', self.own), ('--domain', 'example.org')):
            with self.subTest(args=args):
                self.private(self.own, config('example.org', 'token-org'))
                _, err = self.cmail('notify', 'hi', *args, code=3)
                with self.changes_only(self.own):
                    self.shell(f'{cmail} config set CF_SENDING_TOKEN --stdin', err, stdin='token-send\n')
                out, _ = self.typed('setup', *args)
                self.assertIn('(first of: hello@example.org)', self.shell(f'{cmail} send-as', out)[0])

    def test_suggested_commands_name_the_domain_when_another_is_exported(self):
        chosen = self.home / 'chosen.env'
        exported = {'DOMAIN': 'example.com'}
        for path, choose in ((self.own, ()), (chosen, ('--config', chosen))):
            with self.subTest(path=path):
                self.private(path, config('example.org', 'token-org'))
                out, _ = self.typed('send-as', '--domain', 'example.org', *choose, env=exported)
                with self.changes_only(path):
                    shown, _ = self.shell(f"cmail --config '{path}' --domain example.org setup", out, env=exported)
                self.assertIn('hello@example.org -> ', shown)
                self.assertIn("CF_ZONE_ID='" + 'c' * 32, path.read_text())
                # config set goes by the file, whatever is exported.
                _, err = self.cmail('notify', 'hi', '--domain', 'example.org', *choose, env=exported, code=3)
                with self.changes_only(path):
                    self.shell(f"cmail --config '{path}' config set CF_SENDING_TOKEN --stdin", err, stdin='token-send\n', env=exported)
        # The default file too: without --domain the exported one would go before the one in the file.
        exported = {'DOMAIN': 'example.org'}
        out, _ = self.typed('send-as', '--domain', 'example.com', env=exported)
        with self.changes_only(self.default):
            shown, _ = self.shell('cmail --domain example.com setup', out, env=exported)
        self.assertIn('hello@example.com -> ', shown)
        self.assertIn("CF_ZONE_ID='" + 'a' * 32, self.default.read_text())
        # Without --domain, its messages stay as they are.
        self.assertIn('pending steps with cmail setup, then', self.typed('send-as', env=exported)[0])

    def test_suggested_commands_name_an_exported_domain_that_is_not_in_the_chosen_file(self):
        chosen = self.home / 'chosen.env'
        cmail, exported = f"cmail --config '{chosen}'", {'DOMAIN': 'Example.org'}
        for later in ({}, exported):  # the variable was for one command, or is still exported
            for args, env in ((('--config', chosen), {}), ((), {'ENV_FILE': str(chosen)})):
                with self.subTest(args=args, later=later):
                    self.private(chosen, config('example.com', 'token-chosen'))
                    _, err = self.cmail('notify', 'hi', *args, env={**env, **exported}, code=3)
                    self.assertIn(f'run {cmail} --domain example.org sending enable in a terminal', err)
                    with self.changes_only(chosen):  # a setting goes in the file, whatever is exported
                        self.shell(f'{cmail} config set CF_SENDING_TOKEN --stdin', err, stdin='token-send\n', env=later)
                    self.assertNotIn('example.org', chosen.read_text())
                    out, _ = self.typed('send-as', *args, env={**env, **exported})
                    with self.changes_only(chosen):
                        out, _ = self.shell(f'{cmail} --domain example.org setup', out, env=later)
                    self.assertIn('hello@example.org -> ', out)
        # An invalid value names no domain, and the one that is in the file needs no name.
        for domain in ('bad', '', 'example.org'):
            self.private(chosen, config('example.org', 'token-org'))
            _, err = self.typed('notify', '--stdin', '--config', chosen, env={'DOMAIN': domain}, code=2)
            self.assertIn(f'echo done | {cmail} notify --stdin\n', err)

    def test_a_file_that_cannot_be_read_does_not_hide_the_domain(self):
        chosen = self.home / 'chosen.env'
        unreadable = lambda path: self.private(path, config('example.com', 'token-com') + 'a line that is not an assignment\n')
        for path, choose, cmail in ((self.default, (), 'cmail --domain example.org'),
                                    (chosen, ('--config', chosen), f"cmail --config '{chosen}' --domain example.org")):
            with self.subTest(path=path):
                unreadable(path)
                _, err = self.typed('setup', '--domain', 'example.org', *choose, code=3)
                self.assertIn(f'rerun {cmail} setup. Use {cmail} status', err)
                self.assertNotIn('config set', err)  # which would change DOMAIN for example.com
                command = f'{cmail} setup --destination EMAIL --addresses LIST'
                self.assertIn(f'with {command} (', err)
                if path == chosen:
                    out, _ = self.cmail('config', 'check', '--domain', 'example.org', *choose, code=3)
                    self.assertIn(f'rerun {cmail} config check.', out)
                # Once the file is corrected, the command is for example.org.
                self.private(path, config('example.com', 'token-com'))
                with self.changes_only(self.own if path == self.default else path):
                    out, _ = self.shell(command.replace('EMAIL', OWNER).replace('LIST', 'hello'),
                                        err.replace('EMAIL', OWNER).replace('LIST', 'hello'), text='token-org\n')
                self.assertIn('hello@example.org -> ', out)
                self.own.unlink(missing_ok=True)

    def test_a_chosen_default_file_that_cannot_be_read_is_named_for_another_domain(self):
        broken = 'not an assignment\n'
        for choose, env in ((('--config', self.default), {}), ((), {'CMAIL_CONFIG': str(self.default)})):
            for domain, cmail in (('example.org', f"cmail --config '{self.default}' --domain example.org"), ('example.com', 'cmail')):
                with self.subTest(choose=choose, domain=domain):
                    self.private(self.default, config('example.com', 'token-com') + broken)
                    _, err = self.typed('setup', '--domain', domain, *choose, env=env, code=3)
                    self.assertIn(f'rerun {cmail} setup. Use {cmail} status', err)
                    # Once the file is corrected, --domain alone would be for a file of example.org.
                    self.private(self.default, config('example.com', 'token-com'))
                    with self.changes_only(self.default):
                        out, _ = self.shell(f'{cmail} setup', err)
                    self.assertIn(f'hello@{domain} -> ', out)

    def test_config_init_suggests_setup_of_the_file_it_made(self):
        chosen = self.home / 'chosen.env'
        exported = {'DOMAIN': 'example.com'}
        out, _ = self.cmail('config', 'init', '--config', chosen, '--domain', 'example.org', env=exported)
        with self.changes_only(chosen):
            out, _ = self.shell(f"cmail --config '{chosen}' --domain example.org setup", out, env=exported, text=OWNER + '\ntoken-org\n')
        self.assertIn('hello@example.org -> ', out)
        # A file that the environment names goes before the default one.
        self.default.unlink()
        named = {'CMAIL_CONFIG': str(chosen)}
        out, _ = self.cmail('config', 'init', '--config', self.default, '--domain', 'example.org', env=named)
        with self.changes_only(self.default):
            self.shell(f"cmail --config '{self.default}' setup", out, env=named, text=OWNER + '\ntoken-org\n')

    def test_a_missing_own_file_chosen_by_path_is_the_one_to_create(self):
        self.private(self.default, config('example.org', 'token-org'))
        _, err = self.cmail('notify', 'hi', '--config', self.own, '--domain', 'example.org', code=3)
        cmail = f"cmail --config '{self.own}' --domain example.org"
        self.assertIn(f'create it with {cmail} config init, or run {cmail} setup\n', err)
        with self.changes_only(self.own):
            self.shell(f'{cmail} setup', err, text=OWNER + '\nhello\ntoken-org\n')

    def test_a_file_left_in_domains_does_not_take_the_place_of_the_split_layout(self):
        self.two_domains(self.default)
        store = self.store('other.org')
        self.private(self.own, config('example.org', 'token-org'))
        exported = {'DOMAIN': 'example.org'}
        _, err = self.cmail('notify', 'hi', env=exported, code=3)
        with self.changes_only(store):
            self.shell(f"cmail --config '{self.default}' --domain example.org setup", err, text=OWNER + '\nhello\n', env=exported)
        self.assertIn('example.org', json.loads(store.read_text())['domains'])

    def test_setup_goes_before_a_token_when_the_split_env_is_missing(self):
        self.two_domains(self.default, destination=OWNER, addresses=['hello'])
        self.default.unlink()
        cmail, exported = 'cmail --domain example.org', {'CLOUDFLARE_API_TOKEN': 'token-env'}
        _, err = self.cmail('notify', 'hi', '--domain', 'example.org', env=exported, code=3)
        self.assertIn(f'CF_SENDING_TOKEN is not set, and {self.default} does not exist — run {cmail} setup first\n', err)
        out, _ = self.cmail('sending', 'enable', '--dry-run', '--domain', 'example.org', env=exported)
        self.assertIn(f'CF_SENDING_TOKEN is not set.\tRun {cmail} setup first.\n', out)
        self.shell(f'{cmail} setup', err, env=exported)
        _, err = self.cmail('notify', 'hi', '--domain', 'example.org', code=3)
        with self.changes_only(self.default):
            self.shell(self.SET_SENDING, err, stdin='token-send\n')

    def test_suggested_commands_are_for_a_domain_without_a_file(self):
        cmail = 'cmail --domain example.org'
        self.answer(**{'/zones?name=example.org': self.LIMITED})
        shown = {}
        for args in (('status',), ('list',), ('setup', '--dry-run'), ('forward', 'hello')):
            _, shown[args[0]] = self.typed(*args, '--domain', 'Example.org', code=1)
            self.assertIn(f'wait before rerunning {cmail} setup\n', shown[args[0]])
        self.assertIn(f'uses {self.default}; {cmail} setup creates {self.own}', shown['setup'])
        self.assertNotRegex(shown['setup'], r'cmail (?!--)')
        self.answer(**self.cloudflare('example.org', 'c' * 32))
        # The preview reads the default file, but a setting for this domain does not belong there.
        forbidden = {'_status': 403, 'success': False, 'errors': [{'code': 9109, 'message': 'forbidden'}]}
        self.answer(**{'/zones?name=example.org': {'success': True, 'result': []}, '/accounts': forbidden})
        out, err = self.typed('setup', '--dry-run', '--domain', 'example.org', code=1)
        self.assertIn(f'example.org has no configuration file, so run {cmail} setup first,\n', out + err)
        self.assertNotIn('config set', out + err)
        self.answer(**self.cloudflare('example.org', 'c' * 32))
        with self.changes_only(self.own):
            out, _ = self.shell(f'{cmail} setup', shown['status'], text=OWNER + '\nhello\ntoken-org\n')
        self.assertIn('hello@example.org -> ' + OWNER, out)
        self.assertIn("DOMAIN='example.org'\n", self.own.read_text())
        # Now that it has a file, the same run names that file.
        self.answer(**{'/zones?name=example.org': self.LIMITED, '/zones/' + 'c' * 32: self.LIMITED})
        self.assertIn(f"wait before rerunning cmail --config '{self.own}' setup\n",
                      self.cmail('status', '--domain', 'example.org', code=1)[1])

    def test_a_setup_that_stops_before_it_has_a_file_keeps_the_domain(self):
        _, err = self.typed('setup', '--registrar', 'godaddy', '--domain', 'example.org', code=1)  # there is no gddy
        self.assertFalse(self.own.exists())
        with self.changes_only(self.own):
            self.shell(f"cmail --config '{self.own}' --domain example.org setup", err, text=OWNER + '\nhello\ntoken-org\n')
        self.assertIn("DOMAIN='example.org'\n", self.own.read_text())

    def test_setup_goes_before_a_setting_in_a_file_that_is_missing(self):
        missing = self.home / 'missing.env'
        exported = {'DOMAIN': 'example.org', 'DEST_EMAIL': OWNER, 'CLOUDFLARE_API_TOKEN': 'token-env', 'CF_ZONE_ID': 'c' * 32}
        cmail = f"cmail --config '{missing}'"
        _, err = self.cmail('notify', 'hi', '--config', missing, env=exported, code=3)
        self.assertIn(f'CF_SENDING_TOKEN is not set, and {missing} does not exist — run {cmail} --domain example.org setup first\n', err)
        out, _ = self.cmail('sending', 'enable', '--dry-run', '--config', missing, env=exported)
        self.assertIn(f'CF_SENDING_TOKEN is not set.\tRun {cmail} --domain example.org setup first.\n', out)
        with self.changes_only(missing):
            self.shell(f'{cmail} --domain example.org setup', err, env=exported)
        _, err = self.cmail('notify', 'hi', '--config', missing, env=exported, code=3)
        with self.changes_only(missing):
            self.shell(f'{cmail} config set CF_SENDING_TOKEN --stdin', err, stdin='token-send\n')


if __name__ == '__main__':
    unittest.main()
