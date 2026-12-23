#!/usr/bin/env python3
"""Offline tests for `cmail config migrate`, from the files of v0.8.0 to .env and domains.json.
HOME is a temporary directory; credentials and providers are synthetic."""
import contextlib
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture_server import FixtureServer  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get('CMAIL_BIN', ROOT / 'target' / 'debug' / 'cmail'))
ZONES = {'example.com': 'a' * 32, 'example.org': 'c' * 32}


def config(domain, token, extra=''):
    return f'DOMAIN={domain}\nDEST_EMAIL=me@{domain}\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN={token}\n{extra}'


class Migrate(unittest.TestCase):
    # The default file has a sending token and example.org has none; example.net has another main token.
    MAIN = '# mine\n' + config('example.com', 'token-1', f"CF_SENDING_TOKEN=token-send\nNOTIFY_FROM=alerts\nCF_ZONE_ID={'a' * 32}\n")
    ORG = config('example.org', 'token-1', f"SAVED_INBOXES='hello@example.org:me@example.org,b@example.net'\nCF_ZONE_ID={'c' * 32}\n")
    NET = config('example.net', 'token-2', 'REGISTRAR=godaddy\nGDDY_ENV=ote\nGDDY_PAT=token-pat\nCF_SENDING_TOKEN=token-send\n')

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.directory = self.home / 'my config/cmail'
        self.main = self.directory / '.env'
        self.store = self.directory / 'domains.json'
        self.directory.mkdir(parents=True)
        self.auth, responses = self.home / 'auth', self.home / 'responses.json'
        responses.write_text('{}')
        server = FixtureServer(str(responses), str(self.home / 'calls'), auth_log=str(self.auth))
        self.addCleanup(server.close)
        self.env = {'HOME': str(self.home), 'XDG_CONFIG_HOME': str(self.directory.parent), 'PATH': '/usr/bin:/bin',
                    'LANG': 'C.UTF-8', 'CMAIL_CF_API': server.url, 'BROWSER': 'true'}

    def write(self, **files):
        """Private files by name, such as env for .env and example_org for domains/example.org.env."""
        for name, body in files.items():
            path = self.main if name == 'env' else self.own(name.replace('_', '.'))
            path.parent.mkdir(mode=0o700, exist_ok=True)
            path.write_text(body)
            path.chmod(0o600)

    def own(self, domain):
        return self.directory / 'domains' / (domain + '.env')

    def old_layout(self):
        self.write(env=self.MAIN, example_org=self.ORG, example_net=self.NET)

    def run_cmail(self, *args, code=0, stdin=subprocess.DEVNULL, env=None):
        result = subprocess.run([str(BIN), *map(str, args)], stdin=stdin, capture_output=True, text=True,
                                env={**self.env, **(env or {})}, cwd=self.home, timeout=30)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        self.assertNotIn('token-', result.stdout + result.stderr)
        return result.stdout, result.stderr

    def migrate(self, *args, **options):
        return self.run_cmail('config', 'migrate', *args, **options)

    def typed(self, text, *args, **options):
        """Run at a terminal where `text` was typed already."""
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        os.write(master, text.encode())
        try:
            return self.run_cmail(*args, stdin=slave, **options)
        finally:
            os.close(slave)

    def tree(self, directory=None):
        """Every file with its content and mode, without backups."""
        directory = directory or self.directory
        files = {str(p.relative_to(directory)): (p.read_text(), oct(p.stat().st_mode & 0o777))
                 for p in directory.rglob('*') if p.is_file()}
        return {name: file for name, file in files.items() if not name.startswith('backup-')}

    def backups(self):
        return sorted(self.directory.glob('backup-*'))

    def effective(self, domain):
        """The settings and tokens that commands use for a domain, without DRY_RUN."""
        data = json.loads(self.run_cmail('config', 'show', '--domain', domain, '--format', 'json')[0])['data']
        del data['settings']['DRY_RUN']
        self.auth.unlink(missing_ok=True)
        self.run_cmail('list', '--domain', domain, code=1)  # the fixture knows no zone, but it sees the token
        used = {line.split()[-1] for line in self.auth.read_text().splitlines()}
        return data['settings'], data['secrets'], used

    def test_a_dry_run_shows_the_plan_and_changes_nothing(self):
        self.old_layout()
        before = self.tree()
        out, err = self.migrate('--dry-run')
        self.assertEqual(err, '')
        for shown in ('example.com, from .env', 'example.org, from domains/example.org.env',
                      'example.net, from domains/example.net.env', 'CLOUDFLARE_API_TOKEN: the shared token',
                      'CLOUDFLARE_API_TOKEN: CLOUDFLARE_API_TOKEN__EXAMPLE_NET, added to .env',
                      'CF_SENDING_TOKEN: CF_SENDING_TOKEN__EXAMPLE_COM, added to .env', 'CF_SENDING_TOKEN: not set',
                      'There is no shared CF_SENDING_TOKEN, because these domains have none: example.org',
                      'The default domain is example.com.', '1. Copy the old files to backup-DATE-TIME',
                      'Create domains.json', 'Delete domains/example.net.env, domains/example.org.env'):
            self.assertIn(shown, out)
        self.assertEqual((self.tree(), self.backups()), (before, []))
        # Without a terminal nobody can answer.
        out, err = self.migrate(code=2)
        self.assertEqual(out, '')
        self.assertIn('add --yes', err)
        self.assertIn('cancelled — nothing was changed', self.typed('n\n', 'config', 'migrate', code=1)[1])
        self.assertEqual((self.tree(), self.backups()), (before, []))
        self.typed('y\n', 'config', 'migrate')
        self.assertTrue(self.store.exists())

    def test_the_command_is_for_the_default_location_and_every_domain(self):
        self.old_layout()
        before = self.tree()
        for args, message in ((('--config', self.main), 'not on --config'), (('--domain', 'example.org'), 'does not accept --domain'),
                              (('--format', 'json'), 'JSON is available for')):
            self.assertIn(message, self.migrate('--yes', *args, code=2)[1])
        self.assertEqual(self.tree(), before)
        _, err = self.migrate('--dry-run', env={'CMAIL_CONFIG': str(self.home / 'other.env'), 'DOMAIN': 'example.org'})
        self.assertIn('CMAIL_CONFIG is set, so other commands use the file it names', err)

    def test_every_domain_keeps_its_settings_and_tokens(self):
        self.old_layout()
        domains = ('example.com', 'example.org', 'example.net')
        before = {domain: self.effective(domain) for domain in domains}
        self.assertEqual(len({str(used) for _, _, used in before.values()}), 2)
        # What is exported is neither compared nor saved.
        out, _ = self.migrate('--yes', env={'CLOUDFLARE_API_TOKEN': 'token-env', 'DEST_EMAIL': 'env@example.net', 'DOMAIN': 'example.net'})
        self.assertIn(f'Moved 3 domains to {self.store}. The tokens are in {self.main}.', out)
        self.assertEqual({domain: self.effective(domain) for domain in domains}, before)
        self.assertEqual(self.tree()['.env'], (
            "# mine\nCLOUDFLARE_API_TOKEN=token-1\nCF_SENDING_TOKEN__EXAMPLE_COM='token-send'\n"
            "CLOUDFLARE_API_TOKEN__EXAMPLE_NET='token-2'\nGDDY_PAT__EXAMPLE_NET='token-pat'\n", '0o600'))
        self.assertEqual(set(self.tree()), {'.env', 'domains.json'})
        self.assertEqual(self.store.stat().st_mode & 0o777, 0o600)
        store = json.loads(self.store.read_text())
        self.assertEqual((store['default'], list(store['domains'])), ('example.com', ['example.com', 'example.net', 'example.org']))
        self.assertEqual(store['domains']['example.org'], {
            'destination': 'me@example.org', 'addresses': ['hello'], 'zone_id': 'c' * 32,
            'saved_inboxes': {'hello@example.org': ['me@example.org', 'b@example.net']}})
        # An old path still means its domain, and the command has nothing left to do.
        self.assertIn('me@example.org', self.run_cmail('config', 'show', '--config', self.own('example.org'))[0])
        after = self.tree()
        self.assertIn('domains.json is in use already; there is nothing to migrate.', self.migrate('--yes')[0])
        self.assertEqual((self.tree(), len(self.backups())), (after, 1))

    def test_a_saved_dry_run_is_named(self):
        self.write(env=self.MAIN + 'DRY_RUN=1\n', example_org=self.ORG + 'DRY_RUN=0\n', example_net=self.NET + 'DRY_RUN=1\n')
        out, _ = self.migrate('--dry-run')
        warnings = [line for line in out.splitlines() if line.startswith('Warning: ')]
        self.assertEqual(warnings, [
            f'Warning: {file} has DRY_RUN=1, which is not kept: setup of {domain} is no longer only a preview — '
            'to see one first, add --dry-run to a command'
            for file, domain in (('.env', 'example.com'), ('domains/example.net.env', 'example.net'))])
        # It is shown before the question, and with --yes too.
        self.assertIn(warnings[0], self.migrate('--yes', '--quiet')[1])
        self.assertNotIn('DRY_RUN', self.main.read_text() + self.store.read_text())

    def test_the_default_domain_is_asked_for_only_if_the_default_file_has_none(self):
        for main in ({}, {'env': 'DOMAIN=\nDEST_EMAIL=me@example.net\nCLOUDFLARE_API_TOKEN=token-1\n'}):
            for answer, default in (('1\ny\n', 'example.net'), ('3\ny\n', None), (None, None)):
                with self.subTest(main=main, answer=answer):
                    for path in (self.main, self.store):
                        path.unlink(missing_ok=True)
                    self.write(example_org=self.ORG, example_net=self.NET, **main)
                    if answer:
                        out, err = self.typed(answer, 'config', 'migrate')
                        self.assertIn('  1) example.net\n  2) example.org\n  3) no default domain\n', err)
                    else:
                        out, err = self.migrate('--yes')
                        self.assertNotIn('Which domain', err)
                    self.assertIn('There is no default domain, because .env is for none.', err)
                    self.assertEqual(json.loads(self.store.read_text()).get('default'), default)
                    if default:
                        self.assertIn(f'The default domain is {default}.', out)
                        continue
                    self.assertIn('to choose one, run: cmail domains default DOMAIN', out)
                    self.assertIn('(example.net, example.org)', self.run_cmail('config', 'show', code=3)[1])
                    self.assertIn('there is nothing to migrate', self.migrate('--yes')[0])
                    self.run_cmail('domains', 'default', 'example.org')

    def test_the_default_file_goes_before_a_file_for_the_same_domain(self):
        self.write(env=self.MAIN, example_com=config('example.com', 'token-old', 'DRY_RUN=1\n'), example_org=self.ORG)
        before = self.effective('example.com')
        out, _ = self.migrate('--dry-run')
        self.assertIn('Only in the backup:\n  domains/example.com.env, because .env is for example.com too and is used instead\n', out)
        self.assertNotIn('Warning', out)
        self.migrate('--yes')
        self.assertEqual(self.effective('example.com'), before)
        self.assertNotIn('token-old', str(self.tree()))
        self.assertIn('token-old', (self.backups()[0] / 'domains/example.com.env').read_text())

    def test_a_second_run_finishes_after_a_stop(self):
        self.old_layout()
        old = self.tree()
        self.migrate('--yes')
        new = self.tree()
        backup, = self.backups()
        named = ''.join(line + '\n' for line in new['.env'][0].splitlines() if '__' in line)
        # A run that was killed leaves the files like this.
        for step, main, store in ((1, self.MAIN, False), (2, self.MAIN + named, False), (3, self.MAIN + named, True), (4, None, True)):
            with self.subTest(step=step):
                self.old_layout()
                self.main.write_text(main or new['.env'][0])
                if not store:
                    self.store.unlink()
                for domain in ('example.com', 'example.org', 'example.net'):
                    self.assertIn('me@' + domain, self.run_cmail('config', 'show', '--domain', domain)[0])
                out, err = self.migrate('--yes')
                self.assertIn(f'1. The old files are in {backup.name} already; the copies hold your tokens', err)
                self.assertIn('Removed what was left of the old files.' if store else 'Moved 3 domains', out)
                self.assertEqual((self.tree(), self.backups()), (new, [backup]))
                self.assertEqual(self.tree(backup), old)

    def test_a_file_that_is_not_valid_stops_it_before_any_change(self):
        self.old_layout()
        good = self.tree()
        for name, body, mode, problem in (
                ('example.org', self.ORG, 0o644, 'must have mode 600'),
                ('example.org', 'DOMAIN=example.com\n', 0o600, 'DOMAIN is example.com, but the file name is for another domain'),
                ('example.org', 'DEST_EMAIL=nobody\n', 0o600, 'DEST_EMAIL has an invalid value'),
                ('example.org', 'token-pasted\n', 0o600, 'line 1: use NAME=value'),
                ('nodomain', self.ORG, 0o600, 'its name must be a domain in lowercase and .env'),
                # Commands do not use this one, but it is not deleted unread either.
                ('example.com', 'OTHER=1\n', 0o600, 'line 1: unsupported key')):
            with self.subTest(problem=problem):
                path = self.own(name)
                path.write_text(body)
                path.chmod(mode)
                before = self.tree()
                for args in (('--dry-run',), ('--yes',)):
                    out, err = self.migrate(*args, code=3)
                    self.assertEqual(out, '')
                    self.assertIn(f'nothing was changed — {path}: ', err)
                    self.assertIn(problem, err)
                self.assertEqual((self.tree(), self.backups()), (before, []))
                path.unlink()
                self.old_layout()
                self.assertEqual(self.tree(), good)
        self.own('example.org').unlink()
        self.own('example.org').symlink_to(self.home / 'elsewhere')
        self.assertIn(str(self.own('example.org')), self.migrate('--yes', code=3)[1])
        self.own('example.org').unlink()
        self.main.chmod(0o644)
        self.assertIn(f'nothing was changed — {self.main}: selected config must have mode 600', self.migrate('--yes', code=3)[1])
        self.assertFalse(self.store.exists())

    def test_other_files_are_listed_with_the_command_that_imports_them(self):
        self.old_layout()
        work, copy = self.directory / 'work.env', self.directory / 'copy.env'
        work.write_text(config('example.edu', 'token-1'))
        copy.write_text(self.ORG)
        out, _ = self.migrate('--dry-run')
        listed = out[out.index('Not migrated:'):]
        command = f"cmail domains import '{work}'"
        self.assertIn(f'  work.env; to add it: {command}\n', listed)
        self.assertIn('  copy.env, which cannot be imported: example.org is already configured', listed)
        self.migrate('--yes')
        self.assertEqual((work.read_text(), copy.read_text()), (config('example.edu', 'token-1'), self.ORG))
        self.assertNotIn('example.edu', self.store.read_text())
        self.shell(command)
        self.assertIn('example.edu', self.store.read_text())

    def old_paths(self, domain):
        """Each way in which a script can name the file that a domain had: the options and the environment."""
        old = str(self.own(domain))
        return (('--config', old), {}), ((), {'CMAIL_CONFIG': old}), ((), {'ENV_FILE': old})

    def test_config_set_through_an_old_path_changes_only_that_domain(self):
        self.old_layout()
        self.migrate('--yes')
        tokens = self.main.read_bytes()
        expected = json.loads(self.store.read_text())
        for number, (options, env) in enumerate(self.old_paths('example.org')):
            with self.subTest(options=options, env=env):
                self.run_cmail('config', 'set', 'NOTIFY_FROM', f'cron{number}', *options, env=env)
                expected['domains']['example.org']['notify_from'] = f'cron{number}'
                self.assertEqual(json.loads(self.store.read_text()), expected)
        self.assertEqual(self.main.read_bytes(), tokens)
        self.assertEqual(set(self.tree()), {'.env', 'domains.json'})  # the old file is not created again

    def test_the_old_path_of_a_removed_domain_fails_and_names_it(self):
        self.old_layout()
        self.migrate('--yes')
        self.run_cmail('domains', 'remove', 'example.org', '--yes')
        before = self.tree()
        command = f"cmail --config '{self.main}' --domain example.org setup"
        message = f'{self.own("example.org")} does not exist, and example.org is not in domains.json — to add it, run {command}'
        for options, env in self.old_paths('example.org'):
            for args in (('notify', 'done'), ('list',), ('status',), (), ('forward', 'hello', '--destination', 'me@example.net'),
                         ('send-as',), ('sending', 'enable', '--dry-run'), ('config', 'show'), ('config', 'set', 'NOTIFY_FROM', 'x'),
                         ('list', '--domain', 'example.org')):
                with self.subTest(args=args, options=options, env=env):
                    out, err = self.run_cmail(*args, *options, env=env, code=3)
                    self.assertEqual(out, '')
                    self.assertIn(message, ' '.join(err.split()))
            # These show it among their checks, and never suggest to create the old file again.
            for args in (('doctor', '--offline'), ('config', 'check')):
                with self.subTest(args=args, options=options, env=env):
                    out, err = self.run_cmail(*args, *options, '--format', 'json', env=env, code=3)
                    self.assertEqual(json.loads(out)['data']['checks'][0]['state'], 'fail')
                    self.assertNotIn('config init', out + err)
                    self.assertIn(message, ' '.join(err.split()))
            # An exported domain does not replace the file that these need.
            for args in (('config', 'set', 'NOTIFY_FROM', 'x'), ('doctor', '--offline'), ('list',)):
                with self.subTest(args=args, options=options, env=env, exported='DOMAIN'):
                    _, err = self.run_cmail(*args, *options, env={**env, 'DOMAIN': 'example.org'}, code=3)
                    self.assertIn(message, ' '.join(err.split()))
        self.assertEqual(self.tree(), before)
        self.assertFalse(self.auth.exists())  # and Cloudflare is never asked
        # These need only a domain and a token, so without a file they work with both given, as in 0.8.0.
        for given, env in ((('--domain', 'example.org'), {}), ((), {'DOMAIN': 'example.org'})):
            with self.subTest(given=given, env=env):
                self.run_cmail('list', '--config', self.own('example.org'), *given, env={**env, 'CLOUDFLARE_API_TOKEN': 'token-env'}, code=1)
                self.assertTrue(self.auth.exists())  # the fixture knows no zone, but it was asked
                self.auth.unlink()
        # The other old paths still work, and the printed command is for domains.json, also where a variable names the old path.
        self.assertIn('me@example.net', self.run_cmail('config', 'show', '--config', self.own('example.net'))[0])
        self.env['CMAIL_CONFIG'] = str(self.own('example.org'))
        self.assertIn(f'example.org is not in {self.store} yet; setup adds it', self.shell(
            f'{command} --dry-run --destination me@example.org --addresses hello', stops=True))

    def shell(self, command, stops=False, program='/bin/sh'):
        """Paste a printed command in a shell, where it works unless it `stops`, and return what it says on stderr."""
        (self.home / 'cmail').unlink(missing_ok=True)
        (self.home / 'cmail').symlink_to(BIN)
        result = subprocess.run([program, '-c', command], timeout=20, cwd='/', capture_output=True, text=True,
                                env={**self.env, 'PATH': f"{self.home}:{self.env['PATH']}"})
        self.assertEqual(result.returncode != 0, stops, result.stdout + result.stderr)
        return result.stderr

    def go_back(self, out, **options):
        return self.shell(re.search(r'^To go back to cmail 0\.8\.0, run: (.*)$', out, re.M)[1], **options)

    def test_the_printed_command_brings_the_old_files_back(self):
        for files in ({'env': self.MAIN, 'example_org': self.ORG, 'example_net': self.NET}, {'example_org': self.ORG}):
            with self.subTest(files=list(files)):
                for path in (self.main, self.store):
                    path.unlink(missing_ok=True)
                self.write(**files)
                old = self.tree()
                out, _ = self.migrate('--yes')
                backup = self.backups()[-1]
                self.assertIn(f'The old files are in {backup}. They hold your tokens', out)
                self.assertEqual({oct(p.stat().st_mode & 0o777) for p in (backup, backup / 'domains')}, {'0o700'})
                self.assertEqual(self.tree(backup), old)
                (self.directory / 'domains').rmdir()  # it is empty now
                self.go_back(out)
                self.assertEqual(self.tree(), old)
        # domains/ can be a link to another directory.
        (self.directory / 'domains').rename(self.home / 'elsewhere')
        (self.directory / 'domains').symlink_to(self.home / 'elsewhere')
        out, _ = self.migrate('--yes')
        self.assertFalse(self.own('example.org').exists())
        self.go_back(out)
        self.assertEqual((self.own('example.org').read_text(), self.store.exists()), (self.ORG, False))

    def test_the_way_back_loses_nothing_that_was_changed_since(self):
        self.old_layout()
        old = self.tree()
        kept = []
        for number in ('1', '2'):
            out, _ = self.migrate('--yes')
            self.run_cmail('domains', 'add', f'new{number}.example.edu')
            for args in ((), ('--domain', 'example.org', '--name', 'own')):
                token = self.home / 'token'
                token.write_text(f'token-new-{number}{len(args)}')
                with token.open() as stdin:
                    self.run_cmail('config', 'set', 'CLOUDFLARE_API_TOKEN', '--stdin', *args, stdin=stdin)
            kept += [f'new{number}.example.edu', f'token-new-{number}0', f'token-new-{number}4']
            self.go_back(out)
            self.assertEqual(self.tree(), old)
            # A second time it stops before it changes anything.
            backups = [self.tree(backup) for backup in self.backups()]
            self.go_back(out, stops=True)
            self.assertEqual((self.tree(), [self.tree(backup) for backup in self.backups()]), (old, backups))
            # The next migration does not use the same backup, so the second way back keeps these too.
            copies = ''.join(body for backup in self.backups() for body, _ in self.tree(backup).values())
            for text in kept:
                self.assertIn(text, copies)
        self.assertEqual(len(self.backups()), 2)

    def test_the_way_back_keeps_a_file_that_the_old_cmail_saved_since(self):
        self.old_layout()
        old = self.tree()
        out, _ = self.migrate('--yes')
        backup, = self.backups()
        # As `domains import` of cmail 0.8.0 does, which still works if .env has no named token.
        newer = config('example.net', 'token-newer')
        self.write(example_net=newer)
        self.assertEqual(self.go_back(out),
                         f'kept domains/example.net.env, which was saved since; the older one is in {backup.name}\n')
        self.assertEqual(self.tree(), {**old, 'domains/example.net.env': (newer, '0o600')})
        self.assertEqual((backup / 'domains/example.net.env').read_text(), self.NET)

    def test_an_earlier_way_back_changes_nothing_after_the_next_migration(self):
        self.old_layout()
        old = self.tree()
        printed, kept = [], []
        for number in ('1', '2'):
            printed.append(self.migrate('--yes')[0])
            self.run_cmail('domains', 'add', f'new{number}.example.edu')
            token = self.home / 'token'
            token.write_text(f'token-new-{number}')
            with token.open() as stdin:
                self.run_cmail('config', 'set', 'CLOUDFLARE_API_TOKEN', '--stdin', '--domain', 'example.org', '--name', 'own', stdin=stdin)
            kept += [f'new{number}.example.edu', f'token-new-{number}']
            if number == '1':
                self.go_back(printed[0])

        def files():
            return self.tree(), [self.tree(backup) for backup in self.backups()]

        before = files()
        used = f'{self.backups()[0].name} was used to go back already; nothing was changed\n'
        self.assertEqual(self.go_back(printed[0], stops=True), used)
        self.assertEqual(files(), before)
        # Nor if only one of the new files is still in that backup.
        (self.backups()[0] / 'domains.json').rename(self.home / 'domains.json')
        before = files()
        self.assertEqual(self.go_back(printed[0], stops=True), used)
        self.assertEqual(files(), before)
        (self.home / 'domains.json').rename(self.backups()[0] / 'domains.json')
        self.go_back(printed[1])
        self.assertEqual(self.tree(), old)
        copies = ''.join(body for backup in self.backups() for body, _ in self.tree(backup).values())
        for text in kept:
            self.assertIn(text, copies)

    def test_the_way_back_works_in_every_shell(self):
        self.old_layout()
        old = self.tree()
        for program in filter(None, map(shutil.which, ('sh', 'dash', 'bash', 'zsh', 'fish'))):
            with self.subTest(program=program):
                out, _ = self.migrate('--yes')
                self.go_back(out, program=program)
                self.assertEqual(self.tree(), old)
                self.assertIn('nothing was changed', self.go_back(out, program=program, stops=True))
        # One command with quoted words means the same in all of them, also where fish is not installed.
        self.assertRegex(out, r"(?m)^To go back to cmail 0\.8\.0, run: sh -c '[^'\\]*' sh( '[^'\\]*')+$")

    @unittest.skipIf(os.geteuid() == 0, 'root can read everything')
    def test_the_way_back_fails_if_a_file_cannot_be_copied(self):
        self.old_layout()
        out, _ = self.migrate('--yes')
        # The first of two, so the one after it does not hide the failure.
        (self.backups()[0] / 'domains/example.net.env').chmod(0)
        self.go_back(out, stops=True)

    def stderr_terminal(self, *args, code=0):
        """What a command prints on stderr when that is a terminal."""
        master, slave = pty.openpty()
        output = self.home / 'stdout'
        try:
            with output.open('w') as stdout:
                process = subprocess.Popen([str(BIN), *map(str, args)], stdin=subprocess.DEVNULL, stdout=stdout, stderr=slave,
                                           env={**self.env, 'TERM': 'xterm', 'COLUMNS': '200'}, cwd=self.home)
            self.addCleanup(process.kill)
            os.close(slave)
            shown = b''
            with contextlib.suppress(OSError):  # Linux reports the closed end like this
                while part := os.read(master, 4096):
                    shown += part
            self.assertEqual(process.wait(timeout=20), code, shown.decode())
            return output.read_text(), shown.decode()
        finally:
            os.close(master)

    def test_the_old_layout_mentions_the_command_once_at_a_terminal(self):
        self.old_layout()
        command = 'cmail config migrate'
        for args in (('config', 'show'), ('config', 'path'), ('config', 'show', '--domain', 'example.org'), ('domains', 'list')):
            with self.subTest(args=args):
                out, err = self.stderr_terminal(*args)
                self.assertEqual((out.count(command), err.count(command)), (0, 1), err)
                for quiet in (('--quiet',), ('--format', 'json')):
                    self.assertNotIn(command, ''.join(self.stderr_terminal(*args, *quiet)))
                # Scripts and cron jobs see no new output.
                self.assertEqual(self.run_cmail(*args)[1], '')
        # An error that names it is enough, and so is the command itself.
        self.assertEqual(''.join(self.stderr_terminal('domains', 'default', code=3)).count(command), 1)
        self.assertNotIn(command, ''.join(self.stderr_terminal('config', 'migrate', '--dry-run')))
        self.assertNotIn(command, self.stderr_terminal('completion', 'bash')[1])
        # Not for a file somewhere else, and not in the new layout.
        other = self.home / 'other.env'
        other.write_text(self.ORG)
        other.chmod(0o600)
        self.assertNotIn(command, self.stderr_terminal('config', 'show', '--config', other)[1])
        self.migrate('--yes')
        self.assertNotIn(command, self.stderr_terminal('config', 'show')[1])

    def test_domains_default_names_a_command_that_works(self):
        self.assertIn('to create it, run cmail config init', self.run_cmail('domains', 'default', code=3)[1])
        for args in ((), ('--yes',), ('--dry-run',)):
            run = self.typed('', 'config', 'migrate', *args)
            self.assertIn('nothing to migrate.\nNext: cmail config init', run[0])
        self.assertEqual(self.tree(), {})
        # The template of v0.8.0 names no domain, but it is in the old layout too.
        self.write(env=(ROOT / '.env.example').read_text())
        self.assertIn('first run cmail config migrate', ' '.join(self.run_cmail('domains', 'default', code=3)[1].split()))
        self.assertIn('ADDRESSES, REGISTRAR, GDDY_ENV in .env, which is for no domain', self.migrate('--yes')[1])
        self.run_cmail('domains', 'add', 'example.org')
        self.assertEqual(self.run_cmail('domains', 'default')[0], 'example.org\n')

    def test_it_waits_for_other_programs_in_both_directories(self):
        self.old_layout()
        for directory in (self.directory, self.directory / 'domains'):
            with self.subTest(directory=directory):
                before = self.tree()
                self.store.unlink(missing_ok=True)
                self.old_layout()
                fd = os.open(directory, os.O_RDONLY)
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX)
                    process = subprocess.Popen([str(BIN), 'config', 'migrate', '--yes'], stdin=subprocess.DEVNULL, env=self.env,
                                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    self.addCleanup(process.kill)
                    time.sleep(0.5)
                    self.assertIsNone(process.poll())
                    self.assertFalse(self.store.exists(), before)
                finally:
                    os.close(fd)
                self.assertEqual(process.wait(timeout=20), 0)
                self.assertTrue(self.store.exists())

    @unittest.skipIf(os.geteuid() == 0, 'root can write everywhere')
    def test_a_backup_that_cannot_be_written_changes_nothing(self):
        self.old_layout()
        before = self.tree()
        self.directory.chmod(0o500)
        self.addCleanup(self.directory.chmod, 0o700)
        _, err = self.migrate('--yes', code=1)
        self.assertIn(f'could not copy the old files to a backup in {self.directory}; nothing was changed', err)
        self.assertEqual(self.tree(), before)


if __name__ == '__main__':
    unittest.main()
