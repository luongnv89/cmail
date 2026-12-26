#!/usr/bin/env python3
"""Offline CLI subprocess contracts. Credentials and providers are synthetic."""
import json
import os
import re
import shlex
import shutil
import signal
import socket
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture_server import FixtureServer  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
# The binary under test; scripts/test.sh builds it and exports CMAIL_BIN.
BIN = Path(os.environ.get('CMAIL_BIN', ROOT / 'target' / 'debug' / 'cmail'))
KEYS = ('DOMAIN', 'DEST_EMAIL', 'ADDRESSES', 'NOTIFY_FROM', 'SAVED_INBOXES', 'CLOUDFLARE_API_TOKEN', 'CF_SENDING_TOKEN', 'REGISTRAR', 'GDDY_ENV', 'GDDY_PAT',
        'CF_ZONE_ID', 'CF_ACCOUNT_ID', 'DRY_RUN', 'ENV_FILE', 'NO_COLOR', 'FORCE_COLOR', 'CLICOLOR_FORCE',
        'COLORTERM', 'COLUMNS', 'LC_ALL', 'LC_CTYPE', 'XDG_CONFIG_HOME')
FIXTURE = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello,contact\nCLOUDFLARE_API_TOKEN=synthetic-token\nGDDY_ENV=ote\n"

class CLI(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.directory = Path(self.tmp.name)
        # The default file, so that messages name cmail without --config.
        self.config = self.directory / 'cmail/.env'
        self.config.parent.mkdir(mode=0o700)
        self.config.write_text(FIXTURE)
        self.config.chmod(0o600)
        self.mock = self.directory / 'bin'
        self.mock.mkdir()
        self.calls = self.directory / 'calls'
        self.env = {k: v for k, v in os.environ.items() if k not in KEYS and not k.startswith('CMAIL_')}
        self.env['PATH'] = str(self.mock) + os.pathsep + self.env['PATH']
        self.env['XDG_CONFIG_HOME'] = str(self.directory)
        self.env['ENV_FILE'] = str(self.config)
        self.env['TEST_CALLS'] = str(self.calls)
        self.env['TERM'] = 'xterm-256color'
        self.env['LANG'] = 'C.UTF-8'
        # No fixture server unless a test calls cloudflare(): any API call fails fast.
        self.env['CMAIL_CF_API'] = 'http://127.0.0.1:9/client/v4'
        # Public DNS lookups (sending enable) also go to a dead loopback port.
        self.env['CMAIL_DOH_URL'] = 'http://127.0.0.1:9/dns-query'
        self.tool('gddy', "printf '%s\\n' '{\"data\":[{\"env\":\"ote\",\"expired\":false}]}'")

    def tool(self, name, body):
        path = self.mock / name
        path.write_text('#!/usr/bin/env bash\nset -euo pipefail\n' + body + '\n')
        path.chmod(0o700)

    def invoke(self, *args, env=None, input=None):
        settings = dict(self.env)
        settings.update(env or {})
        kwargs = dict(text=True, capture_output=True, env=settings, timeout=5)
        if input is None:
            # Detach the child from the runner's stdin: a launcher holding it
            # open (a pty without EOF) would let a reading command block until
            # the timeout, making the verdict depend on the launch method.
            kwargs['stdin'] = subprocess.DEVNULL
        else:
            kwargs['input'] = input
        return subprocess.run([str(BIN), *args], **kwargs)

    def cloudflare(self):
        self.zone = 'a' * 32
        self.account = 'b' * 32
        self.fixtures = {
            '/user/tokens/verify': {'success': True, 'result': {'status': 'active'}},
            '/zones?name=example.com': {'success': True, 'result': [{'id': self.zone, 'name':'example.com'}]},
            '/zones/'+self.zone: {'success': True, 'result': {'id':self.zone, 'name':'example.com', 'status':'active',
                    'account':{'id':self.account}, 'name_servers':['alice.ns.cloudflare.com','bob.ns.cloudflare.com']}},
            '/zones/'+self.zone+'/email/routing': {'success': True, 'result': {'enabled':True,'status':'ready'}},
            '/accounts/'+self.account+'/email/routing/addresses?per_page=50&page=1': {
                    'success':True,'result':[{'email':'owner@example.net','verified':'2026-01-01T00:00:00Z'}]},
            '/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1': {'success':True,'result':[]},
        }
        self.fixture_file = self.directory / 'responses.json'
        self.save_responses()
        self.server = FixtureServer(str(self.fixture_file), str(self.calls))
        self.addCleanup(self.server.close)
        self.env['CMAIL_CF_API'] = self.server.url
        self.tool('gddy', r'''printf 'gddy %s\n' "$1 $2" >> "$TEST_CALLS"
case "$1 $2" in
  'auth status') printf '%s\n' '{"data":[{"env":"ote","expired":false}]}' ;;
  'domain get') printf '%s\n' '{"data":{"nameServers":["alice.ns.cloudflare.com","bob.ns.cloudflare.com"]}}' ;;
  *) exit 99 ;;
esac''')

    def save_responses(self):
        self.fixture_file.write_text(json.dumps(self.fixtures))

    def test_help_every_level(self):
        commands = [(), ('setup',), ('status',), ('list',), ('forward',), ('doctor',), ('send-as',), ('sending',),
                    ('sending', 'enable'), ('notify',), ('config',), ('app',), ('completion',), ('help',)] + [('config', name) for name in ('init','show','check','set','path')]
        for command in commands:
            with self.subTest(command=command):
                result = self.invoke(*command, '--help')
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('Usage:', result.stdout)
                self.assertEqual(result.stderr, '')

    def test_help_command_path(self):
        self.assertEqual(self.invoke('help', 'config', 'set').stdout,
                         self.invoke('config', 'set', '--help').stdout)

    def test_no_command_help_until_configured(self):
        missing = {'ENV_FILE': str(self.directory / 'missing.env')}
        for env, text in ((missing, ''), ({}, 'CLOUDFLARE_API_TOKEN=synthetic-token\n'),
                          ({}, 'DOMAIN=example.com\n')):
            with self.subTest(env=env, config=text):
                if text:
                    self.config.write_text(text)
                result = self.invoke(env=env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('Start here:', result.stdout)
                self.assertIn('With no command, cmail lists', result.stdout)
                self.assertEqual(result.stderr, '')
                self.assertFalse(self.calls.exists())

    def test_version_without_config(self):
        result = self.invoke('--version', env={'ENV_FILE': '/does/not/exist'})
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, 'cmail ' + (ROOT / 'VERSION').read_text().strip() + '\n')

    def test_version_after_a_command_is_that_of_the_binary(self):
        version = self.invoke('--version').stdout
        for args in (('list', '--version'), ('config', 'set', '-V')):
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertEqual((result.returncode, result.stdout, result.stderr), (0, version, ''))

    def app_stub(self, directory):
        """A fake cmail-app in directory that records its arguments, one per line, and exits 0."""
        stub, argv = directory / 'cmail-app', self.directory / 'app-argv'
        stub.write_text('#!/usr/bin/env bash\nprintf "%s\\n" "$#" ${1+"$@"} > ' + shlex.quote(str(argv)) + '\n')
        stub.chmod(0o700)
        return argv

    def copied_cmail(self):
        """This cmail in a directory of its own, so that what lies beside it is up to the test."""
        directory = self.directory / 'install'
        directory.mkdir()
        shutil.copy2(BIN, directory / 'cmail')
        return directory

    # Linux needs a display before cmail app starts anything; elsewhere these values are ignored.
    DISPLAYED = {'DISPLAY': ':0'}

    def test_app_starts_cmail_app_without_reading_exported_settings(self):
        argv = self.app_stub(self.mock)
        exported = dict(self.DISPLAYED, CMAIL_CONFIG=str(self.directory / 'exported.env'), DOMAIN='exported.example')
        for env in (self.DISPLAYED, exported):
            with self.subTest(env=env):
                result = self.invoke('app', env=env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((result.stdout, result.stderr), ('', ''))
                self.assertEqual(argv.read_text(), '0\n', 'exported CMAIL_CONFIG or ENV_FILE must not become --config')
        chosen = str(self.directory / 'chosen config.env')
        result = self.invoke('--config', chosen, 'app', env=exported)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(argv.read_text(), f'2\n--config\n{chosen}\n')

    def test_app_passes_on_a_domain_that_is_given_and_no_other(self):
        argv = self.app_stub(self.mock)
        chosen = str(self.directory / 'chosen config.env')
        env = dict(self.DISPLAYED, DOMAIN='exported.example')
        for args, passed in ((('app', '--domain', 'example.org'), '2\n--domain\nexample.org\n'),
                             (('--domain=example.org', '-c', chosen, 'app'),
                              f'4\n--config\n{chosen}\n--domain\nexample.org\n')):
            with self.subTest(args=args):
                result = self.invoke(*args, env=env)
                self.assertEqual((result.returncode, result.stdout, result.stderr), (0, '', ''))
                self.assertEqual(argv.read_text(), passed)
        argv.unlink()
        result = self.invoke('app', '--domain', 'not_a_domain', env=env)
        self.assertEqual(result.returncode, 3)
        self.assertIn('give --domain a domain name such as example.com, not "not_a_domain"', result.stderr)
        self.assertFalse(argv.exists())

    def test_app_prefers_the_cmail_app_beside_cmail(self):
        install = self.copied_cmail()
        beside, on_path = self.app_stub(install), self.directory / 'app-argv-path'
        self.tool('cmail-app', 'printf "path\\n" > ' + shlex.quote(str(on_path)))
        result = subprocess.run([str(install / 'cmail'), 'app'], text=True, capture_output=True,
                                env=dict(self.env, **self.DISPLAYED), timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(beside.read_text(), '0\n')
        self.assertFalse(on_path.exists(), 'the cmail-app on PATH must not run')

    def test_app_skips_a_cmail_app_beside_cmail_it_cannot_run(self):
        install = self.copied_cmail()
        beside = install / 'cmail-app'
        beside.write_text('#!/usr/bin/env bash\nexit 0\n')  # no executable bit: cmail cannot run it
        beside.chmod(0o644)
        on_path = self.directory / 'app-argv-path'
        self.tool('cmail-app', 'printf "path\\n" > ' + shlex.quote(str(on_path)))
        result = subprocess.run([str(install / 'cmail'), 'app'], text=True, capture_output=True,
                                env=dict(self.env, **self.DISPLAYED), timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(on_path.read_text(), 'path\n', 'the working cmail-app on PATH must run')
        env = dict(self.env, PATH=str(self.mock), **self.DISPLAYED)
        self.mock.joinpath('cmail-app').unlink()
        result = subprocess.run([str(install / 'cmail'), 'app'], text=True, capture_output=True, env=env, timeout=5)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, '')
        self.assertIn('cmail-app was not found next to cmail or on PATH', result.stderr)

    def test_app_that_cannot_start_exits_1_naming_cmail_app(self):
        install = self.copied_cmail()
        beside = install / 'cmail-app'
        beside.write_text('#!/usr/bin/env bash\nexit 0\n')
        beside.chmod(0o010)  # an exec bit the search accepts, but its owner cannot run it
        env = dict(self.env, PATH=str(self.mock), **self.DISPLAYED)
        result = subprocess.run([str(install / 'cmail'), 'app'], text=True, capture_output=True, env=env, timeout=5)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, '')
        self.assertIn('could not start', result.stderr)
        self.assertIn('cmail-app', result.stderr)

    def test_app_without_cmail_app_says_how_to_get_it(self):
        install = self.copied_cmail()
        env = dict(self.env, PATH=str(self.mock), **self.DISPLAYED)
        result = subprocess.run([str(install / 'cmail'), 'app'], text=True, capture_output=True, env=env, timeout=5)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, '')
        self.assertIn('cmail-app was not found next to cmail or on PATH', result.stderr)
        self.assertIn('install cmail-app next to cmail', result.stderr)

    @unittest.skipUnless(sys.platform.startswith('linux'), 'only Linux needs DISPLAY or WAYLAND_DISPLAY for a window')
    def test_app_without_a_display_fails_and_the_cli_still_works(self):
        argv = self.app_stub(self.mock)
        headless = {'DISPLAY': '', 'WAYLAND_DISPLAY': ''}
        result = self.invoke('app', env=headless)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, '')
        self.assertIn('no display: cmail app needs a graphical session', result.stderr)
        self.assertIn('the other cmail commands work without one', result.stderr)
        self.assertFalse(argv.exists(), 'cmail-app must not start without a display')
        for args in (('--version',), ('config', 'show')):
            with self.subTest(args=args):
                self.assertEqual(self.invoke(*args, env=headless).returncode, 0)
        result = self.invoke('app', env={'DISPLAY': '', 'WAYLAND_DISPLAY': 'wayland-0'})
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_app_refuses_json_and_a_domain_for_the_launcher(self):
        argv = self.app_stub(self.mock)
        for args, env, message in ((('app', '--install-launcher', '--domain', 'example.org'), {},
                                    'app --install-launcher does not accept --domain'),
                                   (('app', '--format', 'json'), {}, 'JSON is available for'),
                                   (('app',), {'CMAIL_FORMAT': 'json'}, 'JSON is available for')):
            with self.subTest(args=args, env=env):
                result = self.invoke(*args, env=dict(self.DISPLAYED, **env))
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, '')
                self.assertIn(message, result.stderr)
        self.assertFalse(argv.exists())

    def test_app_help_lists_install_launcher(self):
        result = self.invoke('app', '--help')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('--install-launcher', result.stdout)

    @unittest.skipUnless(sys.platform != 'darwin', 'the launcher bundle is macOS only')
    def test_app_install_launcher_is_refused_off_macos(self):
        home = self.directory / 'home'
        home.mkdir()
        result = self.invoke('app', '--install-launcher', env={'HOME': str(home)})
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, '')
        self.assertIn('--install-launcher creates a macOS app bundle', result.stderr)
        self.assertFalse((home / 'Applications').exists(), 'nothing is created off macOS')

    @unittest.skipUnless(sys.platform == 'darwin', 'the HOME check sits behind the macOS gate')
    def test_app_install_launcher_without_home_says_so(self):
        result = self.invoke('app', '--install-launcher', env={'HOME': ''})
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, '')
        self.assertIn('HOME is not set', result.stderr)

    @unittest.skipUnless(sys.platform == 'darwin', 'the launcher bundle is macOS only')
    def test_app_install_launcher_creates_a_bundle_that_opens_cmail(self):
        home = self.directory / 'home'
        home.mkdir()
        result = self.invoke('app', '--install-launcher', env={'HOME': str(home)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('cmail.app', result.stdout)
        bundle = home / 'Applications' / 'cmail.app'
        launcher = bundle / 'Contents' / 'MacOS' / 'cmail-launcher'
        self.assertTrue(launcher.is_file())
        self.assertTrue(os.access(launcher, os.X_OK), 'the launcher must be executable')
        plist = (bundle / 'Contents' / 'Info.plist').read_text()
        self.assertIn('<key>CFBundleExecutable</key><string>cmail-launcher</string>', plist)
        self.assertIn('<key>CFBundlePackageType</key><string>APPL</string>', plist)
        # the launcher opens cmail: a stub cmail on PATH records the arguments it is given
        argv = self.directory / 'launcher-argv'
        self.tool('cmail', 'printf "%s\\n" "$@" > ' + shlex.quote(str(argv)))
        env = dict(self.env, PATH=str(self.mock) + ':/usr/bin:/bin')
        opened = subprocess.run([str(launcher)], text=True, capture_output=True, env=env, timeout=5)
        self.assertEqual(opened.returncode, 0, opened.stderr)
        self.assertEqual(argv.read_text(), 'app\n', 'the launcher must open cmail through `cmail app`')

    @unittest.skipUnless(sys.platform == 'darwin', 'the launcher bundle is macOS only')
    def test_the_launcher_finds_the_cmail_of_the_installer_without_a_shell_path(self):
        home, installed = self.directory / 'home', self.copied_cmail()
        (home / '.local' / 'bin').mkdir(parents=True)
        install = lambda: subprocess.run([str(installed / 'cmail'), 'app', '--install-launcher'], text=True, capture_output=True, timeout=20,
                                         env=dict(self.env, HOME=str(home), PATH='/usr/bin:/bin'))
        result = install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('cmail-app was not found next to cmail or on PATH, so the launcher opens nothing', result.stderr)
        self.app_stub(installed)
        self.assertNotIn('cmail-app was not found', install().stderr)
        # Finder gives an app this PATH, not the one of a shell.
        argv, stub = self.directory / 'installer-argv', home / '.local' / 'bin' / 'cmail'
        stub.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > ' + shlex.quote(str(argv)) + '\n')
        stub.chmod(0o700)
        # It runs as a copy that looks in directories of the test, never in those of Homebrew on this machine.
        script = (home / 'Applications' / 'cmail.app' / 'Contents' / 'MacOS' / 'cmail-launcher').read_text()
        launcher = self.directory / 'launcher'
        brewed = [self.directory / 'opt-homebrew', self.directory / 'usr-local']
        for real, own in zip(('/opt/homebrew/bin/cmail', '/usr/local/bin/cmail'), brewed):
            self.assertIn(real, script)
            script = script.replace(real, shlex.quote(str(own / 'cmail')))
        self.assertNotRegex(script.split('echo', 1)[0], '/opt/homebrew|/usr/local')
        launcher.write_text(script)
        def opened():
            result = subprocess.run(['/bin/sh', str(launcher)], text=True, capture_output=True, timeout=5,
                                    env={'HOME': str(home), 'PATH': '/usr/bin:/bin:/usr/sbin:/sbin'})
            self.assertEqual(result.returncode, 0, result.stderr)
            return argv.read_text()
        self.assertEqual(opened(), 'app\n')
        # One that Homebrew keeps up to date comes before an older one of the installer.
        for own in reversed(brewed):
            own.mkdir()
            (own / 'cmail').write_text('#!/bin/sh\nprintf "%s\\n" ' + own.name + ' "$@" > ' + shlex.quote(str(argv)) + '\n')
            (own / 'cmail').chmod(0o700)
            self.assertEqual(opened(), own.name + '\napp\n')

    @unittest.skipUnless(sys.platform == 'darwin', 'the launcher bundle is macOS only')
    def test_app_install_launcher_survives_a_brew_upgrade(self):
        home = self.directory / 'home'
        home.mkdir()
        result = self.invoke('app', '--install-launcher', env={'HOME': str(home)})
        self.assertEqual(result.returncode, 0, result.stderr)
        launcher = home / 'Applications' / 'cmail.app' / 'Contents' / 'MacOS' / 'cmail-launcher'
        self.assertNotIn('Cellar', launcher.read_text(), 'the bundle must store no versioned install path')
        # a stub cmail in a versioned install directory, found through PATH
        argv = self.directory / 'upgrade-argv'
        old = self.directory / 'Cellar' / 'cmail' / '0.7.0' / 'bin'
        old.mkdir(parents=True)
        stub = old / 'cmail'
        stub.write_text('#!/usr/bin/env bash\nprintf "%s\\n" "$@" > ' + shlex.quote(str(argv)) + '\n')
        stub.chmod(0o700)
        env = dict(self.env, PATH=str(old) + ':/usr/bin:/bin')
        opened = subprocess.run([str(launcher)], text=True, capture_output=True, env=env, timeout=5)
        self.assertEqual(opened.returncode, 0, opened.stderr)
        self.assertEqual(argv.read_text(), 'app\n')
        # brew upgrade moves cmail to a new versioned directory; the same bundle still opens it
        argv.unlink()
        new = self.directory / 'Cellar' / 'cmail' / '0.8.0' / 'bin'
        new.mkdir(parents=True)
        shutil.move(str(stub), str(new / 'cmail'))
        env = dict(self.env, PATH=str(new) + ':/usr/bin:/bin')
        opened = subprocess.run([str(launcher)], text=True, capture_output=True, env=env, timeout=5)
        self.assertEqual(opened.returncode, 0, opened.stderr)
        self.assertEqual(argv.read_text(), 'app\n', 'the launcher resolves cmail when it runs, not at install time')
        # re-running the flag refreshes the bundle
        result = self.invoke('app', '--install-launcher', env={'HOME': str(home)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(launcher.is_file())

    def test_help_never_loads_config(self):
        sentinel = self.directory / 'executed'
        self.config.write_text(f'touch {sentinel}\n')
        self.assertEqual(self.invoke('setup', '--help').returncode, 0)
        self.assertFalse(sentinel.exists())

    def test_usage_errors_stderr_only(self):
        cases = [('typo',), ('status','extra'), ('setup','--wat'), ('--format','csv','status'),
                 ('--timeout','0','status'), ('--timeout','status'), ('doctor','--wait-timeout','1200'),
                 ('status','--offline'), ('status','--dry-run'), ('status','--stdin'),
                 ('-v','-q','status'), ('--quiet=yes','status'), ('completion','powershell'),
                 ('config','wat'), ('config','set','DOMAIN'), ('setup','--registrar','namecheap'),
                 ('setup','--registrar='), ('setup','--registrar'), ('status','--registrar','manual'),
                 ('doctor','--registrar=godaddy'), ('completion','bash','--domain','example.org'), ('list','extra'),
                 ('list','--registrar','manual'), ('list','--destination','a@example.net'), ('list','--dry-run'),
                 ('list','--domain='), ('status','--destination','a@example.net'),
                 ('forward','hello'), ('forward','--destination','a@example.net'),
                 ('forward','hello','extra','--destination','a@example.net'),
                 ('forward','hello','--destination','a@example.net','--format','json'),
                 ('forward','hello','--destination','a@example.net','--dry-run'),
                 ('forward','hello','--destination','a@example.net','--addresses','hello'),
                 ('forward','hello','--destination','a@example.net','--wait-timeout','5'),
                 ('forward','hello','--destination','a@example.net','--registrar','manual'),
                 ('forward','hello','--destination','a@example.net','--save','b@example.net'), ('forward','hello','--save'),
                 ('forward','hello','--save','a@example.net','--format','json'),
                 ('sending','wat'), ('sending','enable','--dmarc','quarantine'), ('sending','enable','--dmarc'),
                 ('sending','enable','extra'), ('sending','enable','--wait-timeout','0'),
                 ('sending','enable','--destination','a@example.net'), ('--format','json','sending','enable'),
                 ('notify',), ('notify','hi','--stdin'), ('notify',''), ('notify','hi','extra'), ('notify','--to'),
                 ('notify','hi','--dry-run'), ('notify','hi','--to','not-an-email'), ('notify','hi','--from','a@b.com'),
                 ('notify','hi','--subject','a\nb'), ('config','set','DEST_EMAIL','a@example.net','--name','client'),
                 ('config','set','CF_SENDING_TOKEN','--stdin','--name','Client'), ('config','set','CF_SENDING_TOKEN','--stdin','--name','')]
        for args in cases:
            with self.subTest(args=args):
                # Bare forward is a usage error only when stdin is not a terminal.
                result = self.invoke(*args, input='')
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertIn('cmail:', result.stderr)
        self.assertFalse(self.calls.exists())

    def test_usage_errors_say_what_is_missing_or_accepted(self):
        for args, message in ((('forward',), 'arguments were not provided: <ADDRESS>'),
                              (('config', 'set'), 'arguments were not provided: <KEY>'),
                              (('completion', 'powershell'), "'<SHELL>' [possible values: bash, zsh, fish]"),
                              (('sending', 'enable', '--dmarc', 'strict'), '[possible values: auto, none, reject]'),
                              (('stauts',), "unrecognized subcommand 'stauts' — some similar subcommands exist: 'setup', 'status'")):
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(message, result.stderr.splitlines()[0])

    def test_a_wrong_value_hints_at_the_help_that_lists_the_accepted_ones(self):
        for args, command in ((('config', 'set', 'DOMIAN', 'x'), 'config set'), (('setup', '--registrar', 'foo'), 'setup'),
                              (('-c', 'list', 'sending', 'enable', '--dmarc', 'foo'), 'sending enable'),
                              (('completion', 'powershell'), 'completion')):
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(result.stderr.splitlines()[-1], f'hint: cmail {command} --help')

    def test_the_config_hint_is_only_for_a_wrong_configuration(self):
        hint = 'correct the private config'
        result = self.invoke('list', '--domain', 'not_a_domain')
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn('DOMAIN has an invalid value; give --domain a domain name such as example.com, not "not_a_domain"\n', result.stderr)
        self.assertNotIn(hint, result.stderr)
        self.config.write_text(FIXTURE.replace('DEST_EMAIL', '#'))
        result = self.invoke('config', 'check')
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn(hint, result.stderr)

    def test_list_and_status_name_setup_when_nothing_is_configured(self):
        self.config.write_text('')
        for command in ('list', 'status'):
            with self.subTest(command=command):
                result = self.invoke(command)
                self.assertEqual((result.returncode, result.stdout), (3, ''), result.stderr)
                self.assertIn('CLOUDFLARE_API_TOKEN are required; run cmail setup first\n', result.stderr)
                self.assertNotIn('hint:', result.stderr)

    def test_a_chosen_file_that_does_not_exist_is_named(self):
        typo = self.directory / 'typo.env'
        message = f"CLOUDFLARE_API_TOKEN are required, and {typo} does not exist — run cmail --config '{typo}' setup first\n"
        for args in (('list',), ('status',), ('forward', 'hello')):
            with self.subTest(args=args):
                result = self.invoke(*args, '--config', str(typo))
                self.assertEqual((result.returncode, result.stdout), (3, ''), result.stderr)
                self.assertIn(message, result.stderr)
        self.assertFalse(typo.exists())

    def test_config_show_and_check_say_that_the_file_does_not_exist(self):
        typo = self.directory / 'typo.env'
        create = f"cmail --config '{typo}' config init"
        result = self.invoke('config', 'show', '--config', str(typo))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f'{typo} does not exist; to create it, run {create}\n', result.stderr)
        result = self.invoke('config', 'check', '--config', str(typo), '--format', 'json')
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn(f'DOMAIN is required, and {typo} does not exist; to create it, run {create}\n', result.stderr)
        [check] = json.loads(result.stdout)['data']['checks']
        self.assertEqual(check['message'], 'configuration missing')
        self.assertIn(f'Run {create}, then', check['next'])
        self.assertFalse(typo.exists())

    def test_a_wrong_environment_setting_is_named(self):
        for env, message in (({'CMAIL_VERBOSE': 'yes'}, 'CMAIL_VERBOSE must be 0 or 1'),
                             ({'CMAIL_QUIET': 'true'}, 'CMAIL_QUIET must be 0 or 1'),
                             ({'CMAIL_VERBOSE': '1', 'CMAIL_QUIET': '1'}, 'CMAIL_VERBOSE and CMAIL_QUIET cannot both be 1'),
                             ({'CMAIL_FORMAT': 'xml'}, 'CMAIL_FORMAT must be text or json'),
                             ({'CMAIL_TIMEOUT': '0'}, 'CMAIL_TIMEOUT must be a positive integer (at most 999999 seconds)')):
            with self.subTest(env=env):
                result = self.invoke('config', 'path', env=env)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(message, result.stderr)

    def test_a_wrong_time_limit_names_the_accepted_range(self):
        for args in (('--timeout', 'abc', 'list'), ('--timeout', '9' * 20, 'list'), ('--timeout', '0', 'list'),
                     ('setup', '--wait-timeout', '1000000'), ('sending', 'enable', '--wait-timeout', '1.5')):
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("<SECONDS>': must be a positive integer (at most 999999 seconds)", result.stderr)

    def test_config_path_has_no_side_effects(self):
        target = self.directory / 'absent'
        result = self.invoke('config','path','--config',str(target))
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout.strip(), str(target))
        self.assertFalse(target.exists())

    def test_global_options_on_either_side(self):
        first = self.invoke('--config',str(self.config),'config','path')
        second = self.invoke('config','--config='+str(self.config),'path')
        self.assertEqual(first.stdout, second.stdout)
        self.assertEqual(first.returncode, 0)

    def test_offline_doctor_is_read_only(self):
        before = self.config.stat()
        result = self.invoke('doctor','--offline')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('configuration ready', result.stdout)
        after = self.config.stat()
        self.assertEqual(before.st_mtime_ns, after.st_mtime_ns)
        self.assertEqual(before.st_mode, after.st_mode)
        self.assertFalse(self.calls.exists())

    def test_missing_config_not_created_by_doctor(self):
        target = self.directory / 'absent'
        result = self.invoke('doctor','--offline','--config',str(target))
        self.assertEqual(result.returncode, 3)
        self.assertFalse(target.exists())
        self.assertFalse(self.calls.exists())

    def test_doctor_refuses_executable_config(self):
        sentinel = self.directory / 'executed'
        self.config.write_text(f'DOMAIN=$(touch {sentinel})\n')
        result = self.invoke('doctor','--offline')
        self.assertEqual(result.returncode, 3)
        self.assertFalse(sentinel.exists())
        self.assertNotIn('synthetic-token', result.stdout + result.stderr)

    def test_doctor_does_not_repair_permissions(self):
        self.config.chmod(0o644)
        result = self.invoke('doctor','--offline')
        self.assertEqual(result.returncode, 3)
        self.assertEqual(self.config.stat().st_mode & 0o777, 0o644)

    def test_offline_doctor_json(self):
        result = self.invoke('doctor', '--offline', '--format=json')
        self.assertEqual(result.returncode, 0, result.stderr)
        data = json.loads(result.stdout)
        self.assertEqual(data['schema_version'], 1)
        self.assertEqual(data['command'], 'doctor')
        self.assertTrue(all(item['state']=='pass' for item in data['data']['checks']))
        self.assertNotIn('synthetic-token', result.stdout+result.stderr)

    def test_diagnostic_json_survives_input_error(self):
        self.config.write_text('DOMAIN=invalid/domain\n')
        result = self.invoke('doctor', '--offline', '--format=json')
        self.assertEqual(result.returncode, 3)
        self.assertEqual(json.loads(result.stdout)['data']['checks'][-1]['state'], 'fail')

    def styled_status(self, env):
        self.cloudflare()
        return self.invoke('status', env=env)

    def test_piped_output_is_plain(self):
        result=self.styled_status({})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertNotIn('\x1b',result.stdout)
        self.assertNotIn('╭',result.stdout)

    def test_json_never_styled_even_when_forced(self):
        self.cloudflare()
        result=self.invoke('status','--format=json',env={'FORCE_COLOR':'1'})
        self.assertEqual(result.returncode,0,result.stderr)
        json.loads(result.stdout)
        self.assertNotIn('\x1b',result.stdout)

    def test_no_color_wins_over_force_color(self):
        for env,args in (({'FORCE_COLOR':'1','NO_COLOR':'1'},()),({'FORCE_COLOR':'1'},('--no-color',))):
            with self.subTest(env=env):
                self.cloudflare()
                result=self.invoke('status',*args,env=env)
                self.assertEqual(result.returncode,0,result.stderr)
                self.assertNotIn('\x1b',result.stdout)
                self.assertIn('╭─┐',result.stdout)

    def test_forced_color_styles_box(self):
        result=self.styled_status({'FORCE_COLOR':'1'})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('\x1b[',result.stdout)
        self.assertIn('╭─┐',result.stdout)

    def test_ascii_locale_draws_ascii_box(self):
        result=self.styled_status({'FORCE_COLOR':'1','LANG':'C','NO_COLOR':'1'})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertTrue(all(ord(c)<0x80 for c in result.stdout),result.stdout)
        self.assertIn('+-[example.com]',result.stdout)

    def test_hostile_provider_text_is_escaped(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result']=[
            {'id':'r','enabled':True,'matchers':[{'type':'literal','field':'to','value':'evil\x1b[2J\there@example.com'}],
             'actions':[{'type':'forward','value':['owner@example.net']}]}]
        self.save_responses()
        for env in ({},{'FORCE_COLOR':'1','NO_COLOR':'1'}):
            result=self.invoke('status',env=env)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertNotIn('\x1b',result.stdout)
        rule=[l for l in self.invoke('status').stdout.splitlines() if l.startswith('rule')][0]
        self.assertEqual(len(rule.split('\t')),4,rule)

    def styled_lines_fit(self, text, width):
        plain = re.sub(r'\x1b\[[0-9;]*m', '', text)
        wide = [line for line in plain.splitlines() if len(line) > width]
        self.assertEqual(wide, [], plain)

    def test_forced_color_fits_a_phone_terminal(self):
        self.list_fixtures()
        for args in (('status',), ('list',), ('doctor',), ('config', 'show'), ('setup', '--dry-run')):
            for width in ('40', '24'):
                with self.subTest(args=args, width=width):
                    result = self.invoke(*args, env={'FORCE_COLOR': '1', 'COLUMNS': width})
                    self.assertIn('\x1b[', result.stdout)
                    self.styled_lines_fit(result.stdout, int(width))

    def test_list_shows_every_state_at_80_columns(self):
        self.list_fixtures()
        result = self.invoke('list', env={'FORCE_COLOR': '1', 'NO_COLOR': '1', 'COLUMNS': '80'})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('…', result.stdout)
        self.assertEqual(result.stdout.count('● enabled'), 3, result.stdout)
        self.assertEqual(result.stdout.count('✗ disabled'), 2, result.stdout)
        self.assertIn('forwards to', result.stdout)

    def test_piped_output_ignores_width(self):
        self.list_fixtures()
        for args in (('status',), ('list',), ('doctor',), ('config', 'show'), ('setup', '--dry-run')):
            with self.subTest(args=args):
                narrow = self.invoke(*args, env={'COLUMNS': '40'})
                wide = self.invoke(*args, env={'COLUMNS': '200'})
                self.assertEqual(narrow.stdout, wide.stdout)
                self.assertNotIn('\x1b', narrow.stdout)

    def test_errors_wrap_to_the_terminal(self):
        result = self.invoke('config', 'set', 'CLOUDFLARE_API_TOKEN', 'x', env={'FORCE_COLOR': '1', 'COLUMNS': '40'})
        self.assertEqual(result.returncode, 2, result.stderr)
        self.styled_lines_fit(result.stderr, 40)
        self.assertIn('never pass a token', re.sub(r'\s+', ' ', re.sub(r'\x1b\[[0-9;]*m', '', result.stderr)))

    def test_quiet_keeps_errors_and_results(self):
        result=self.invoke('doctor','--offline','--quiet')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('configuration ready',result.stdout)
        self.assertEqual(result.stderr,'')

    def test_no_browser_keeps_manual_url(self):
        self.cloudflare()
        self.config.write_text(FIXTURE.replace('CLOUDFLARE_API_TOKEN=synthetic-token\n',''))
        for opener in ('open','xdg-open','wslview'):
            self.tool(opener, 'printf "browser\\n" >> "$TEST_CALLS"; exit 99')
        result=self.tty_run('setup','--no-browser',answer='\x04',env={'PATH':self.without_gddy()})
        self.assertEqual(result.returncode,1,result.stderr)
        self.assertIn('Open: https://dash.cloudflare.com/profile/api-tokens',result.stderr)
        self.assertIn('no token input',result.stderr)
        self.assertNotIn('browser will open',result.stderr)
        self.assertNotIn('browser',self.calls.read_text() if self.calls.exists() else '')

    def test_token_steps_say_whether_the_browser_opens(self):
        self.cloudflare()
        for opener in ('open','xdg-open','wslview'):
            self.tool(opener, 'printf "browser\\n" >> "$TEST_CALLS"')
        path=self.without_gddy()
        no_token=FIXTURE.replace('CLOUDFLARE_API_TOKEN=synthetic-token\n','')
        for command, text in ((('setup',),no_token),(('sending','enable'),FIXTURE+'CF_ZONE_ID='+self.zone+'\n')):
            for option, said, opened in ((('--no-browser',),'(open the link below)',False),((),'(browser will open)',True)):
                with self.subTest(command=command,option=option):
                    self.config.write_text(text)
                    self.calls.unlink(missing_ok=True)
                    result=self.tty_run(*command,*option,answer='\x04',env={'PATH':path,'BROWSER':''})
                    self.assertIn('Create it now '+said,result.stderr)
                    self.assertIn('Open: https://dash.cloudflare.com/profile/api-tokens',result.stderr)
                    self.assertEqual('browser' in (self.calls.read_text() if self.calls.exists() else ''),opened)

    def test_list_says_on_a_terminal_when_no_mail_is_forwarded(self):
        self.cloudflare()
        zone, routing = self.fixtures['/zones/'+self.zone]['result'], self.fixtures['/zones/'+self.zone+'/email/routing']['result']
        self.fixtures['/zones/'+self.zone+'/email/routing/rules/catch_all'] = {'success': True, 'result': None}
        styled = {'FORCE_COLOR': '1', 'NO_COLOR': '1', 'COLUMNS': '200'}
        for status, enabled, said in (('active', True, None), ('active', False, 'no mail is forwarded: Email Routing is disabled for example.com — run cmail setup to enable it'),
                                      ('pending', True, 'no mail is forwarded yet: example.com is pending at Cloudflare — run cmail setup to finish')):
            with self.subTest(status=status, enabled=enabled):
                zone['status'], routing['enabled'] = status, enabled
                self.save_responses()
                result = self.invoke('list', env=styled)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(said, result.stderr) if said else self.assertEqual(result.stderr, '')
                # Scripts get the same records, no warning and no further request.
                self.calls.unlink()
                self.assertEqual(self.invoke('list').stderr, '')
                self.assertNotIn('/email/routing ', self.calls.read_text())

    def test_status_json_and_text(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result'] = [
            {'id':'rule-1','enabled':True,'matchers':[{'field':'to','type':'literal','value':'hello@example.com'}],
             'actions':[{'type':'forward','value':['owner@example.net']}]}]
        self.save_responses()
        for fmt in ('text','json'):
            result=self.invoke('status','--format',fmt)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertIn('owner@example.net',result.stdout)
            if fmt=='json':
                data=json.loads(result.stdout)
                self.assertEqual(data['command'],'status')
                self.assertEqual(data['data']['zone']['name'],'example.com')
                self.assertEqual(len(data['data']['rules']),1)
            self.assertNotIn('synthetic-token',result.stdout+result.stderr)
        self.assertNotIn('POST',self.calls.read_text())

    def test_status_text_handles_non_forward_rules(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result'] = [
            {'id':'rule-1','enabled':True,'matchers':[{'field':'to','type':'literal','value':'hello@example.com'}],
             'actions':[{'type':'forward','value':['owner@example.net','second@example.org']}]},
            {'id':'rule-2','enabled':True,'matchers':[{'field':'to','type':'literal','value':'bot@example.com'}],
             'actions':[{'type':'worker','value':['parser']}]},
            {'id':'rule-3','enabled':True,'matchers':[{'field':'to','type':'literal','value':'spam@example.com'}],
             'actions':[{'type':'drop'}]},
            {'id':'rule-4','enabled':False,'matchers':[],'actions':[]},
            {'id':'catch-all','enabled':False,'matchers':[{'type':'all'}],'actions':[{'type':'drop'}]}]
        self.save_responses()
        result=self.invoke('status')
        self.assertEqual(result.returncode,0,result.stderr)
        for line in ['rule\thello@example.com\towner@example.net, second@example.org\tenabled',
                     'rule\tbot@example.com\tworker parser\tenabled',
                     'rule\tspam@example.com\tdrop\tenabled',
                     'rule\tcustom matcher\tno action\tdisabled',
                     'rule\tcatch-all\tdrop\tdisabled',
                     'zone\texample.com\tactive', 'routing\tready\tenabled',
                     'destination\towner@example.net\tverified']:
            self.assertIn(line,result.stdout.splitlines())

    def test_status_late_failure_has_no_partial_stdout(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']={
            'success':False,'errors':[{'message':'denied synthetic-token'}], '_status':403}
        self.save_responses()
        result=self.invoke('status','--format=json')
        self.assertEqual(result.returncode,1)
        self.assertEqual(result.stdout,'')
        self.assertIn('HTTP 403',result.stderr)
        self.assertNotIn('synthetic-token',result.stderr)

    def test_status_refuses_wrong_zone(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone]['result']['name']='wrong.example'
        self.save_responses()
        result=self.invoke('status')
        self.assertEqual(result.returncode,1)
        self.assertEqual(result.stdout,'')

    def test_status_rule_pagination(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result_info']={'total_pages':2}
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=2']={
            'success':True,'result':[{'id':'second-page','enabled':False,'matchers':[],'actions':[]}],
            'result_info':{'total_pages':2}}
        self.save_responses()
        result=self.invoke('status','--format=json')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(json.loads(result.stdout)['data']['rules'][0]['id'],'second-page')

    def test_status_rule_pagination_full_first_page(self):
        self.cloudflare()
        rule=lambda i:{'id':'rule-%d'%i,'enabled':True,'matchers':[],'actions':[]}
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']={
            'success':True,'result':[rule(i) for i in range(50)]}
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=2']={
            'success':True,'result':[rule(50)]}
        self.save_responses()
        result=self.invoke('status','--format=json')
        self.assertEqual(result.returncode,0,result.stderr)
        rules=json.loads(result.stdout)['data']['rules']
        self.assertEqual([r['id'] for r in rules],['rule-%d'%i for i in range(51)])
        self.assertIn('/email/routing/rules?per_page=50&page=1',self.calls.read_text())

    def without_gddy(self):
        (self.mock/'gddy').unlink()
        return os.pathsep.join(d for d in self.env['PATH'].split(os.pathsep)
                               if d and not os.path.exists(os.path.join(d,'gddy')))

    def test_doctor_reports_missing_gddy_binary(self):
        path=self.without_gddy()
        result=self.invoke('doctor','--offline','--format=json',env={'PATH':path,'REGISTRAR':'godaddy'})
        checks={c['name']:c['state'] for c in json.loads(result.stdout)['data']['checks']}
        self.assertEqual(checks['gddy'],'fail',result.stdout)
        self.assertEqual(result.returncode,1,result.stderr)

    def test_doctor_godaddy_mode_from_config_requires_gddy(self):
        path=self.without_gddy()
        self.config.write_text(FIXTURE+'REGISTRAR=godaddy\n')
        result=self.invoke('doctor','--offline',env={'PATH':path})
        self.assertEqual(result.returncode,1,result.stdout)
        self.assertIn('gddy missing',result.stdout)

    def test_doctor_manual_mode_never_requires_gddy(self):
        path=self.without_gddy()
        for extra in ('','REGISTRAR=manual\n'):
            with self.subTest(extra=extra):
                self.config.write_text(FIXTURE+extra)
                result=self.invoke('doctor','--offline','--format=json',env={'PATH':path})
                self.assertEqual(result.returncode,0,result.stdout+result.stderr)
                checks={c['name']:c['state'] for c in json.loads(result.stdout)['data']['checks']}
                self.assertNotIn('gddy',checks)
                self.assertEqual(checks['registrar'],'pass')
                self.assertTrue(all(state=='pass' for state in checks.values()),checks)
        self.assertFalse(self.calls.exists())

    def test_online_doctor_and_timeouts(self):
        self.cloudflare()
        result=self.invoke('doctor','--format=json','--timeout=7',env={'REGISTRAR':'godaddy'})
        self.assertEqual(result.returncode,0,result.stderr)
        checks=json.loads(result.stdout)['data']['checks']
        self.assertEqual(checks[-1]['state'],'pass')
        self.assertEqual(checks[-1]['name'],'godaddy')
        self.assertIn('GET /user/tokens/verify',self.calls.read_text())
        result=self.invoke('status','--format=json','--timeout=7','--verbose')
        self.assertIn('(timeout 7s)',result.stderr)
        self.assertIn('gddy auth status',self.calls.read_text())

    def test_a_request_that_reaches_the_time_limit_names_the_limit(self):
        self.cloudflare()
        with socket.create_server(('127.0.0.1', 0)) as silent:  # it takes the connection and never answers
            url = 'http://127.0.0.1:%d/client/v4' % silent.getsockname()[1]
            result = self.invoke('--timeout', '1', 'list', env={'CMAIL_CF_API': url})
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn('Cloudflare did not answer within 1s — try again; --timeout gives each request more time', result.stderr)
        self.assertIn('(no answer within 1s)', result.stderr)
        self.assertNotIn('Network Error', result.stderr)

    def test_online_doctor_manual_mode_skips_godaddy(self):
        self.cloudflare()
        result=self.invoke('doctor','--format=json',env={'PATH':self.without_gddy()})
        self.assertEqual(result.returncode,0,result.stderr)
        checks={c['name']:c['state'] for c in json.loads(result.stdout)['data']['checks']}
        self.assertEqual(checks['cloudflare'],'pass')
        self.assertNotIn('godaddy',checks)
        self.assertNotIn('gddy',self.calls.read_text())

    def test_verbose_status_diagnostics_stderr(self):
        self.cloudflare()
        result=self.invoke('status','--verbose','--format=json')
        self.assertEqual(result.returncode,0,result.stderr)
        json.loads(result.stdout)
        self.assertIn('Request: Cloudflare GET',result.stderr)
        self.assertNotIn('synthetic-token',result.stderr)

    def test_full_dry_run_never_writes(self):
        self.cloudflare()
        before=self.config.read_bytes()
        result=self.invoke('setup','--dry-run','--format=json', env={'GDDY_PAT':'synthetic-pat','REGISTRAR':'godaddy'})
        self.assertEqual(result.returncode,0,result.stderr)
        data=json.loads(result.stdout)['data']
        self.assertTrue(data['dry_run'])
        self.assertEqual(data['registrar'],'godaddy')
        self.assertIn('gddy domain get',self.calls.read_text())
        self.assertEqual(data['blockers'],[])
        self.assertIsInstance(data['elapsed_seconds'],int)
        self.assertEqual(self.config.read_bytes(),before)
        calls=self.calls.read_text()
        self.assertNotIn('POST',calls)
        self.assertNotIn('purchase',calls)
        self.assertNotIn('auth login',calls)
        self.assertNotIn('synthetic-pat',result.stdout+result.stderr)

    def test_legacy_dry_run_is_complete_preview(self):
        self.cloudflare()
        result=self.invoke('setup','--format=json',env={'DRY_RUN':'1','GDDY_PAT':'synthetic-pat','REGISTRAR':'godaddy'})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertTrue(json.loads(result.stdout)['data']['dry_run'])
        self.assertNotIn('POST',self.calls.read_text())

    def test_preview_missing_zone_and_account_never_creates(self):
        self.cloudflare()
        self.fixtures['/zones?name=example.com']['result']=[]
        self.fixtures['/accounts']={'success':True,'result':[]}
        self.save_responses()
        result=self.invoke('setup','--dry-run','--format=json')
        self.assertEqual(result.returncode,0,result.stderr)
        data=json.loads(result.stdout)['data']
        self.assertTrue(data['blockers'])
        actions={a['name']:a for a in data['actions']}
        self.assertEqual(actions['nameservers']['state'],'manual')
        self.assertIn('prints the nameservers to set at your registrar',actions['nameservers']['message'])
        self.assertNotIn('POST',self.calls.read_text())
        self.assertNotIn('gddy',self.calls.read_text())

    def manual_preview(self, *args, env=None):
        result=self.invoke('setup','--dry-run','--format=json',*args,env=dict({'PATH':self.without_gddy()},**(env or {})))
        self.assertEqual(result.returncode,0,result.stderr)
        calls=self.calls.read_text()
        self.assertNotIn('gddy',calls)
        self.assertNotIn('POST',calls)
        data=json.loads(result.stdout)['data']
        return data,{a['name']:a for a in data['actions']}

    def test_manual_preview_active_zone_needs_no_registrar(self):
        self.cloudflare()
        data,actions=self.manual_preview()
        self.assertEqual(data['registrar'],'manual')
        self.assertEqual(data['blockers'],[])
        self.assertNotIn('godaddy',actions)
        self.assertEqual(actions['registrar']['state'],'ready')
        self.assertEqual(actions['nameservers']['state'],'ready')
        self.assertIn('no registrar change needed',actions['nameservers']['message'])
        self.assertNotIn('GoDaddy',json.dumps(data['blockers']))

    def test_manual_preview_pending_zone_lists_nameservers(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone]['result']['status']='pending'
        self.save_responses()
        data,actions=self.manual_preview('--registrar','manual',env={'REGISTRAR':'godaddy'})
        self.assertEqual(data['registrar'],'manual')
        self.assertEqual(data['blockers'],[])
        self.assertEqual(actions['nameservers']['state'],'manual')
        self.assertIn('alice.ns.cloudflare.com, bob.ns.cloudflare.com',actions['nameservers']['message'])
        self.assertIn('Update nameservers at your registrar',actions['nameservers']['next'])
        self.assertEqual(actions['activation']['state'],'wait')

    def test_godaddy_preview_is_opt_in_via_option(self):
        self.cloudflare()
        result=self.invoke('setup','--dry-run','--format=json','--registrar=godaddy')
        self.assertEqual(result.returncode,0,result.stderr)
        data=json.loads(result.stdout)['data']
        self.assertEqual(data['registrar'],'godaddy')
        self.assertTrue(any('GoDaddy' in b for b in data['blockers']))

    def tty_setup(self, *args, env=None):
        settings=dict(self.env); settings.update(env or {})
        return subprocess.run([sys.executable,str(ROOT/'tests'/'run_tty.py'),str(BIN),'setup',*args],
                              text=True,capture_output=True,env=settings,timeout=15)

    def ready_rules(self):
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result']=[
            {'id':'r-'+a,'enabled':True,'matchers':[{'type':'literal','field':'to','value':a+'@example.com'}],
             'actions':[{'type':'forward','value':['owner@example.net']}]} for a in ('hello','contact')]
        self.save_responses()

    def test_manual_setup_active_zone_without_gddy(self):
        self.cloudflare()
        self.ready_rules()
        result=self.tty_setup(env={'PATH':self.without_gddy()})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('Receiving is set up',result.stdout)
        self.assertIn('no registrar changes needed',result.stderr)
        self.assertNotIn('GoDaddy',result.stderr)
        self.assertNotIn('replace ALL nameservers',result.stderr)
        calls=self.calls.read_text()
        self.assertNotIn('gddy',calls)
        self.assertNotIn('POST',calls)
        self.assertNotIn('synthetic-token',result.stdout+result.stderr)
        self.assertIn("CF_ZONE_ID='"+self.zone+"'",self.config.read_text())
        self.assertNotIn('REGISTRAR',self.config.read_text())

    def test_manual_setup_pending_zone_prints_nameservers_and_polls(self):
        self.cloudflare()
        self.ready_rules()
        zone=self.fixtures['/zones/'+self.zone]
        pending=json.loads(json.dumps(zone)); pending['result']['status']='pending'
        # zone lookup, delegation step, first activation poll: pending; then active.
        self.fixtures['/zones/'+self.zone]={'_sequence':[pending,pending,pending,zone]}
        self.save_responses()
        self.env['CMAIL_TEST_SLEEP_LOG']=str(self.calls)
        result=self.tty_setup('--registrar','manual',env={'PATH':self.without_gddy(),'REGISTRAR':'godaddy'})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('Receiving is set up',result.stdout)
        for text in ('Registrar nameservers: example.com','alice.ns.cloudflare.com','bob.ns.cloudflare.com',
                     'replace ALL nameservers','DNSSEC','Copy every DNS record','status: pending','zone active'):
            self.assertIn(text,result.stderr)
        self.assertLess(result.stderr.index('replace ALL nameservers'),result.stderr.index('zone active'))
        calls=self.calls.read_text()
        self.assertNotIn('gddy',calls)
        self.assertIn('sleep 20',calls)
        self.assertGreaterEqual(calls.count('GET /zones/'+self.zone+' '),4)
        self.assertIn("REGISTRAR='manual'",self.config.read_text())

    def test_manual_setup_pending_timeout_is_registrar_neutral(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone]['result']['status']='pending'
        self.save_responses()
        self.env['CMAIL_TEST_SLEEP_LOG']=str(self.calls)
        result=self.tty_setup('--wait-timeout','1',env={'PATH':self.without_gddy()})
        self.assertEqual(result.returncode,1,result.stderr)
        self.assertIn('Setup stopped at: Waiting for zone activation',result.stderr)
        self.assertIn('your domain registrar',result.stderr)
        self.assertIn('cmail never changes nameservers in manual registrar mode',result.stderr)
        self.assertNotIn('GoDaddy',result.stderr)
        self.assertNotIn('delegation may already have changed',result.stderr)
        self.assertNotIn('gddy',self.calls.read_text())

    def test_godaddy_setup_option_requires_gddy(self):
        result=self.tty_setup('--registrar','godaddy',env={'PATH':self.without_gddy()})
        self.assertEqual(result.returncode,1,result.stderr)
        self.assertIn('gddy missing',result.stderr)
        self.assertIn('Setup stopped at: Dependencies',result.stderr)
        self.assertFalse(self.calls.exists())
        self.assertNotIn('REGISTRAR',self.config.read_text())

    def test_godaddy_no_browser_guard_is_opt_in(self):
        for registrar,code in (('godaddy',3),('manual',None)):
            with self.subTest(registrar=registrar):
                result=self.tty_setup('--no-browser','--registrar',registrar,'--wait-timeout','1',
                                      env={'PATH':self.without_gddy() if registrar=='manual' else self.env['PATH']})
                if code: self.assertEqual(result.returncode,code,result.stderr)
                self.assertEqual('requires an existing GDDY_PAT' in result.stderr,registrar=='godaddy')

    def test_godaddy_setup_flow_and_persistence(self):
        self.cloudflare()
        self.ready_rules()
        result=self.tty_setup('--registrar','godaddy')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('Receiving is set up',result.stdout)
        self.assertIn('GoDaddy authentication (ote)',result.stderr)
        self.assertIn('nameservers already point at Cloudflare',result.stderr)
        self.assertNotIn('Registrar nameservers',result.stderr)
        calls=self.calls.read_text()
        self.assertIn('gddy auth status',calls)
        self.assertIn('gddy domain get',calls)
        self.assertIn("REGISTRAR='godaddy'",self.config.read_text())

    def test_preview_conflicting_rule_is_blocker(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result']=[
            {'enabled':False,'matchers':[{'value':'hello@example.com'}],'actions':[]}]
        self.save_responses()
        result=self.invoke('setup','--dry-run','--format=json',env={'GDDY_PAT':'synthetic-pat','REGISTRAR':'godaddy'})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertTrue(json.loads(result.stdout)['data']['blockers'])
        self.assertNotIn('POST',self.calls.read_text())
        # Each blocker names what it blocks.
        for rule in ('hello','contact'):
            self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result'].append(
                {'enabled':False,'matchers':[{'value':rule+'@example.com'}],'actions':[]})
        self.save_responses()
        blockers=json.loads(self.invoke('setup','--dry-run','--format=json').stdout)['data']['blockers']
        self.assertEqual([b.split(': ')[0] for b in blockers],['hello@example.com','contact@example.com'])

    def test_failed_preview_names_the_step_that_failed(self):
        zone='/zones/'+'a'*32
        for path,step,advice in (('/user/tokens/verify','Cloudflare API token','CLOUDFLARE_API_TOKEN'),
                                 ('/zones?name=example.com','Cloudflare zone: example.com','Zone Resources'),
                                 (zone+'/email/routing','Enable Cloudflare Email Routing','Zone Settings'),
                                 (zone+'/email/routing/rules?per_page=50&page=1','Forwarding addresses','Email Routing Rules'),
                                 ('/accounts/'+'b'*32+'/email/routing/addresses?per_page=50&page=1',
                                  'Destination address: owner@example.net','Email Routing Addresses')):
            with self.subTest(step=step):
                self.cloudflare()
                self.fixtures[path]={'success':False,'errors':[{'message':'denied'}],'_status':403}
                self.save_responses()
                result=self.invoke('setup','--dry-run')
                self.assertEqual(result.returncode,1,result.stderr)
                stop=result.stderr.split('Setup stopped at: ')[1]
                self.assertTrue(stop.startswith(step+'\n'),stop)
                self.assertIn(advice,stop)
                self.assertNotIn('config set',stop)

    def test_send_as_requires_terminal_without_writes(self):
        before=self.config.read_bytes()
        result=self.invoke('send-as')
        self.assertEqual(result.returncode,2,result.stderr)
        self.assertIn('requires terminal',result.stderr)
        self.assertEqual(before,self.config.read_bytes())
        self.assertFalse(self.calls.exists())

    def test_invoke_without_input_detaches_the_childs_stdin(self):
        with mock.patch.object(subprocess,'run',wraps=subprocess.run) as run:
            result=self.invoke('send-as')
        self.assertEqual(result.returncode,2,result.stderr)
        kwargs=run.call_args[1]
        self.assertIs(kwargs.get('stdin'),subprocess.DEVNULL)
        self.assertNotIn('input',kwargs)

    def test_invoke_with_input_still_pipes_it(self):
        with mock.patch.object(subprocess,'run',wraps=subprocess.run) as run:
            result=self.invoke('config','set','GDDY_PAT','--stdin',input='synthetic-pat\n')
        self.assertEqual(result.returncode,0,result.stderr)
        kwargs=run.call_args[1]
        self.assertEqual(kwargs.get('input'),'synthetic-pat\n')
        self.assertNotIn('stdin',kwargs)

    def test_existing_rule_on_second_page_is_not_recreated(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result_info']={'total_pages':2}
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=2']={
            'success':True,'result':[{'enabled':True,'matchers':[{'type':'literal','field':'to','value':'hello@example.com'}],
                    'actions':[{'type':'forward','value':['owner@example.net']}]}],
            'result_info':{'total_pages':2}}
        self.save_responses()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result']=[
            {'enabled':True,'matchers':[{'type':'literal','field':'to','value':'contact@example.com'}],
             'actions':[{'type':'forward','value':['owner@example.net']}]}]
        self.save_responses()
        result=self.tty_setup(env={'PATH':self.without_gddy()})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('hello@example.com already exists',result.stderr)
        self.assertNotIn('POST',self.calls.read_text())

    def test_config_init_private_idempotent(self):
        target=self.directory/'new'/'config'
        result=self.invoke('config','init','--config',str(target))
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(target.stat().st_mode & 0o777,0o600)
        self.assertEqual(target.parent.stat().st_mode & 0o777,0o700)
        before=target.read_bytes()
        result=self.invoke('config','init','--config',str(target))
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(target.read_bytes(),before)

    def test_config_show_redacts_and_obeys_precedence(self):
        for fmt in ('text','json'):
            result=self.invoke('config','show','--format',fmt,env={'DOMAIN':'override.example'})
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertIn('override.example',result.stdout)
            self.assertNotIn('synthetic-token',result.stdout+result.stderr)
            if fmt=='json':
                self.assertEqual(json.loads(result.stdout)['data']['secrets']['CLOUDFLARE_API_TOKEN'],'set')

    def test_config_show_masks_misplaced_opaque_alias(self):
        result=self.invoke('config','show','--format=json',env={'ADDRESSES':'a'*40})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertNotIn('a'*40,result.stdout)

    def test_config_check_readiness_and_error_report(self):
        self.assertEqual(self.invoke('config','check').returncode,0)
        result=self.invoke('config','check','--format=json',env={'CLOUDFLARE_API_TOKEN':''})
        self.assertEqual(result.returncode,3)
        self.assertEqual(json.loads(result.stdout)['data']['checks'][0]['state'],'fail')

    def test_a_refused_setting_gets_a_hint_with_what_it_takes(self):
        help_text=re.sub(r'\s+',' ',self.invoke('config','set','--help').stdout)
        for key,value,takes in (('ADDRESSES','hello@secret.example','local parts separated by commas, such as hello,contact'),
                                ('REGISTRAR','secret-one','manual or godaddy'),('CF_ACCOUNT_ID','secret','an ID of 32 hexadecimal digits')):
            with self.subTest(key=key):
                self.config.write_text(FIXTURE)
                result=self.invoke('config','set',key,value)
                self.assertIn(f'cmail: {key} has invalid input\nhint: {key} takes {takes}',result.stderr)
                self.config.write_text(re.sub(f'(?m)^{key}=.*\n','',FIXTURE)+f'{key}={value}\n')
                checked=self.invoke('config','check')
                self.assertIn(f'cmail: {key} has an invalid value\nhint: {key} takes {takes}',checked.stderr)
                self.assertNotIn('secret',result.stdout+result.stderr+checked.stdout+checked.stderr)
                self.assertIn(f'{key}: {takes}',help_text)

    def test_config_check_reports_every_problem_at_once(self):
        self.config.write_text('DOMAIN=example.com\nADDRESSES=a@b\nREGISTRAR=other\n')
        result=self.invoke('config','check','--format=json')
        self.assertEqual(result.returncode,3)
        reasons=['ADDRESSES has an invalid value','REGISTRAR has an invalid value','DEST_EMAIL is required','CLOUDFLARE_API_TOKEN is required']
        [check]=json.loads(result.stdout)['data']['checks']
        self.assertEqual(check['message'],'configuration invalid or incomplete: '+'; '.join(reasons))
        for reason in reasons:
            self.assertIn(f'cmail: {reason}\n',result.stderr)

    def test_config_set_registrar_validation(self):
        for value in ('godaddy','manual'):
            result=self.invoke('config','set','REGISTRAR',value)
            self.assertEqual(result.returncode,0,result.stderr)
            data=json.loads(self.invoke('config','show','--format=json').stdout)['data']
            self.assertEqual(data['settings']['REGISTRAR'],value)
            self.assertNotIn('REGISTRAR',data['secrets'])
        before=self.config.read_bytes()
        for value in ('namecheap','GoDaddy','godaddy '):
            with self.subTest(value=value):
                result=self.invoke('config','set','REGISTRAR',value)
                self.assertEqual(result.returncode,3,result.stderr)
                self.assertEqual(self.config.read_bytes(),before)
        self.assertEqual(self.invoke('config','check',env={'REGISTRAR':'namecheap'}).returncode,3)
        self.config.write_text(FIXTURE)
        data=json.loads(self.invoke('config','show','--format=json').stdout)['data']
        self.assertEqual(data['settings']['REGISTRAR'],'manual')
        self.assertIn('REGISTRAR',self.invoke('config','set','--help').stdout)

    def test_config_set_public_and_zone_invalidation(self):
        self.config.write_text(FIXTURE+'CF_ZONE_ID='+('a'*32)+'\n')
        result=self.invoke('config','set','DOMAIN','new.example')
        self.assertEqual(result.returncode,0,result.stderr)
        data=json.loads(self.invoke('config','show','--format=json').stdout)['data']['settings']
        self.assertEqual(data['DOMAIN'],'new.example')
        self.assertEqual(data['CF_ZONE_ID'],'')
        self.assertEqual(self.config.stat().st_mode & 0o777,0o600)

    def test_config_secret_stdin_roundtrip_never_echoes(self):
        value="opaque '$literal"
        result=self.invoke('config','set','GDDY_PAT','--stdin',input=value+'\n')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertNotIn(value,result.stdout+result.stderr)
        result=self.invoke('config','show','--format=json')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(json.loads(result.stdout)['data']['secrets']['GDDY_PAT'],'set')
        self.assertNotIn(value,result.stdout+result.stderr)

    def test_sending_token_is_a_stdin_only_secret(self):
        value='synthetic-sending-secret'
        result=self.invoke('config','set','CF_SENDING_TOKEN',value)
        self.assertEqual(result.returncode,2,result.stderr)
        self.assertIn('secret settings require --stdin',result.stderr)
        self.assertNotIn(value,self.config.read_text())
        result=self.invoke('config','set','CF_SENDING_TOKEN','--stdin',input=value+'\n')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertNotIn(value,result.stdout+result.stderr)
        result=self.invoke('config','show','--format=json')
        self.assertEqual(result.returncode,0,result.stderr)
        data=json.loads(result.stdout)['data']
        self.assertEqual(data['secrets']['CF_SENDING_TOKEN'],'set')
        self.assertNotIn(value,result.stdout+result.stderr)

    def test_named_tokens_are_secrets_read_from_the_file_only(self):
        name='CLOUDFLARE_API_TOKEN__CLIENT'
        exported={name:'envnamed'}
        settings=FIXTURE.replace('owner@example.net','filenamed@example.net')+'NOTIFY_FROM=envnamed\n'
        # A public value that holds a secret is redacted, which shows whether cmail took the value as one.
        for saved,destination in ((name+'=filenamed\n','<redacted>'),('','filenamed@example.net')):
            self.config.write_text(settings+saved)
            with self.subTest(saved=saved):
                result=self.invoke('config','show','--format=json',env=exported)
                self.assertEqual(result.returncode,0,result.stderr)
                data=json.loads(result.stdout)['data']['settings']
                self.assertEqual(data['DEST_EMAIL'],destination)
                self.assertEqual(data['NOTIFY_FROM'],'envnamed')
        self.config.write_text(settings+name+'=filenamed\n')
        for args in (('config','show'),('config','check'),('config','set','NOTIFY_FROM','hello'),('doctor',)):
            with self.subTest(args=args):
                result=self.invoke(*args)
                self.assertNotIn('filenamed',result.stdout+result.stderr)
        self.assertIn(name+'=filenamed\n',self.config.read_text())

    def test_an_exported_named_token_is_not_the_shared_one(self):
        self.config.write_text(FIXTURE.replace('CLOUDFLARE_API_TOKEN=synthetic-token\n',''))
        result=self.invoke('config','check',env={'CLOUDFLARE_API_TOKEN__CLIENT':'envnamed'})
        self.assertEqual(result.returncode,3)
        self.assertIn('CLOUDFLARE_API_TOKEN is required',result.stderr)

    def test_a_key_with_another_suffix_is_refused_with_its_line_number(self):
        self.config.write_text(FIXTURE+'DOMAIN__CLIENT=pasted-secret\n')
        result=self.invoke('config','check')
        self.assertEqual(result.returncode,3)
        self.assertIn('line 6: unsupported key',result.stderr)
        self.assertNotIn('pasted-secret',result.stdout+result.stderr)

    def test_bare_sending_prints_its_help(self):
        result=self.invoke('sending')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('enable',result.stdout)
        self.assertFalse(self.calls.exists())

    def test_config_stdin_rejects_controls_and_large_input(self):
        before=self.config.read_bytes()
        for value in ('first\nsecond\n','hello\0world','a'*4097):
            with self.subTest(value=value[:10]):
                result=self.invoke('config','set','GDDY_PAT','--stdin',input=value)
                self.assertEqual(result.returncode,3,result.stderr)
                self.assertEqual(self.config.read_bytes(),before)

    def test_config_stdin_accepts_size_limit_with_optional_newline(self):
        for suffix in ('','\n'):
            result=self.invoke('config','set','GDDY_PAT','--stdin',input='a'*4096+suffix)
            self.assertEqual(result.returncode,0,result.stderr)

    def test_secret_arguments_and_unknown_keys_rejected(self):
        for args in [('GDDY_PAT','never-echo-this'),('UNKNOWN','value')]:
            result=self.invoke('config','set',*args)
            self.assertEqual(result.returncode,2,result.stderr)
            self.assertNotIn('never-echo-this',result.stdout+result.stderr)

    def test_config_path_precedence(self):
        chosen=self.directory/'chosen'
        result=self.invoke('config','path',env={'CMAIL_CONFIG':str(chosen)})
        self.assertEqual(result.stdout.strip(),str(chosen))
        result=self.invoke('config','path','--config',str(self.config),env={'CMAIL_CONFIG':str(chosen)})
        self.assertEqual(result.stdout.strip(),str(self.config))

    def list_fixtures(self):
        self.cloudflare()
        rules='/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1'
        literal=lambda value:[{'type':'literal','field':'to','value':value}]
        self.fixtures['/accounts/'+self.account+'/email/routing/addresses?per_page=50&page=1']['result'].append(
            {'email':'pending@example.org','verified':None})
        self.fixtures[rules]['result']=[
            {'id':'r1','name':'fwd hello','enabled':True,'matchers':literal('hello@example.com'),
             'actions':[{'type':'forward','value':['Owner@example.net']}]},
            {'id':'r2','enabled':False,'matchers':literal('contact@example.com'),
             'actions':[{'type':'forward','value':['pending@example.org','ghost@example.io']}]},
            {'id':'r3','enabled':True,'matchers':literal('spam@example.com'),'actions':[{'type':'drop'}]},
            {'id':'r4','enabled':True,'matchers':literal('bot@example.com'),'actions':[{'type':'worker','value':['parser']}]},
            {'id':'ca','enabled':True,'matchers':[{'type':'all'}],'actions':[{'type':'drop'}]}]
        self.fixtures['/zones/'+self.zone+'/email/routing/rules/catch_all']={'success':True,'result':
            {'id':'ca','enabled':False,'matchers':[{'type':'all'}],'actions':[{'type':'forward','value':['owner@example.net']}]}}
        self.save_responses()

    def test_list_json(self):
        self.list_fixtures()
        result=self.invoke('list','--format=json')
        self.assertEqual(result.returncode,0,result.stderr)
        data=json.loads(result.stdout)
        self.assertEqual(data['command'],'list')
        data=data['data']
        self.assertEqual((data['domain'],data['zone_id']),('example.com',self.zone))
        self.assertEqual([a['address'] for a in data['addresses']],
                         ['bot@example.com','contact@example.com','hello@example.com','spam@example.com'])
        contact=data['addresses'][1]
        self.assertFalse(contact['enabled'])
        self.assertEqual(contact['actions'][0]['destinations'],[{'email':'pending@example.org','state':'unverified'},
                                                                {'email':'ghost@example.io','state':'unregistered'}])
        self.assertEqual(data['addresses'][2]['actions'][0]['destinations'][0]['state'],'verified')
        self.assertEqual(data['addresses'][3]['actions'],[{'type':'drop','value':[]}])
        self.assertFalse(data['catch_all']['enabled'])
        self.assertEqual(data['catch_all']['actions'][0]['destinations'][0]['state'],'verified')
        self.assertNotIn('POST',self.calls.read_text())
        self.assertNotIn('synthetic-token',result.stdout+result.stderr)

    def test_list_text(self):
        self.list_fixtures()
        result=self.invoke('list')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(result.stdout,
            'bot@example.com\tworker parser\tenabled\n'
            'contact@example.com\tpending@example.org (unverified), ghost@example.io (unregistered)\tdisabled\n'
            'hello@example.com\tOwner@example.net (verified)\tenabled\n'
            'spam@example.com\tdrop\tenabled\n'
            'catch-all\towner@example.net (verified)\tdisabled\n')
        styled=self.invoke('list',env={'FORCE_COLOR':'1','NO_COLOR':'1','COLUMNS':'200'})
        self.assertIn('example.com addresses',styled.stdout)
        self.assertIn('ghost@example.io (unregistered)',styled.stdout)

    def test_no_command_lists_default_domain(self):
        self.list_fixtures()
        for args in ((), ('--format', 'json'), ('-f', 'text')):
            with self.subTest(args=args):
                bare = self.invoke(*args)
                listed = self.invoke('list', *args)
                self.assertEqual(bare.returncode, 0, bare.stderr)
                self.assertEqual(bare.stdout, listed.stdout)
                self.assertEqual(bare.stderr, listed.stderr)
        self.assertIn('hello@example.com\tOwner@example.net (verified)\tenabled\n', self.invoke().stdout)
        self.assertEqual(json.loads(self.invoke('--format', 'json').stdout)['command'], 'list')

    def test_no_command_configured_from_environment(self):
        self.list_fixtures()
        env = {'ENV_FILE': str(self.directory / 'missing.env'), 'DOMAIN': 'example.com',
               'CLOUDFLARE_API_TOKEN': 'synthetic-token'}
        bare = self.invoke(env=env)
        self.assertEqual(bare.returncode, 0, bare.stderr)
        self.assertEqual(bare.stdout, self.invoke('list', env=env).stdout)
        self.assertNotIn('Start here:', bare.stdout)

    def test_no_command_reports_unreadable_configuration(self):
        self.config.chmod(0o644)
        result = self.invoke()
        self.assertEqual(result.returncode, 3)
        self.assertEqual(result.stdout, '')
        self.assertEqual(result.stderr, self.invoke('list').stderr)
        self.assertFalse(self.calls.exists())

    def test_no_command_json_needs_configuration(self):
        result = self.invoke('--format', 'json', env={'ENV_FILE': str(self.directory / 'missing.env')})
        self.assertEqual(result.returncode, 3)
        self.assertEqual(result.stdout, '')
        self.assertFalse(self.calls.exists())

    def test_list_empty_domain(self):
        self.cloudflare()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules/catch_all']={'success':True,'result':None}
        self.save_responses()
        result=self.invoke('list')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(result.stdout,'catch-all\t\tnot configured\n')

    def test_list_domain_override_uses_zone_lookup(self):
        self.list_fixtures()
        other='c'*32
        self.config.write_text(FIXTURE+'CF_ZONE_ID='+self.zone+'\n')
        self.fixtures['/zones?name=example.org']={'success':True,'result':[{'id':other,'name':'example.org'}]}
        self.fixtures['/zones/'+other]={'success':True,'result':{'id':other,'name':'example.org','status':'active',
                                                                'account':{'id':self.account}}}
        self.fixtures['/zones/'+other+'/email/routing/rules?per_page=50&page=1']={'success':True,'result':[
            {'id':'o1','enabled':True,'matchers':[{'type':'literal','field':'to','value':'sales@example.org'}],
             'actions':[{'type':'forward','value':['owner@example.net']}]}]}
        self.fixtures['/zones/'+other+'/email/routing/rules/catch_all']={'success':True,'result':
            {'enabled':False,'matchers':[{'type':'all'}],'actions':[{'type':'drop'}]}}
        self.save_responses()
        result=self.invoke('list','--domain','Example.ORG','--format','json')
        self.assertEqual(result.returncode,0,result.stderr)
        data=json.loads(result.stdout)['data']
        self.assertEqual((data['domain'],data['zone_id']),('example.org',other))
        self.assertEqual([a['address'] for a in data['addresses']],['sales@example.org'])
        calls=self.calls.read_text()
        self.assertIn('GET /zones?name=example.org',calls)
        self.assertNotIn('/zones/'+self.zone,calls)

    def test_list_rule_pagination(self):
        self.list_fixtures()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=1']['result_info']={'total_pages':2}
        self.fixtures['/zones/'+self.zone+'/email/routing/rules?per_page=50&page=2']={'success':True,'result':[
            {'id':'p2','enabled':True,'matchers':[{'type':'literal','field':'to','value':'apex@example.com'}],
             'actions':[{'type':'forward','value':['owner@example.net']}]}],'result_info':{'total_pages':2}}
        self.save_responses()
        result=self.invoke('list','--format=json')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(json.loads(result.stdout)['data']['addresses'][0]['address'],'apex@example.com')

    def test_list_late_failure_has_no_partial_stdout(self):
        self.list_fixtures()
        self.fixtures['/zones/'+self.zone+'/email/routing/rules/catch_all']={
            'success':False,'errors':[{'message':'denied synthetic-token'}],'_status':403}
        self.save_responses()
        result=self.invoke('list')
        self.assertEqual(result.returncode,1)
        self.assertEqual(result.stdout,'')
        self.assertIn('HTTP 403',result.stderr)
        self.assertNotIn('synthetic-token',result.stderr)

    def test_list_requires_domain(self):
        self.config.write_text('CLOUDFLARE_API_TOKEN=synthetic-token\n')
        result=self.invoke('list')
        self.assertEqual(result.returncode,3)
        self.assertEqual(result.stdout,'')
        self.assertFalse(self.calls.exists())

    NEW = 'new@example.org'

    def forward_fixtures(self, verified='2026-02-01T00:00:00Z', registered=True):
        self.cloudflare()
        self.rules_path = '/zones/'+self.zone+'/email/routing/rules'
        literal = lambda value: [{'type':'literal','field':'to','value':value}]
        self.rule = {'id':'r1','name':'fwd hello@example.com','enabled':True,'priority':3,
                     'matchers':literal('hello@example.com'),'actions':[{'type':'forward','value':['owner@example.net']}]}
        self.fixtures[self.rules_path+'?per_page=50&page=1']['result'] = [self.rule,
            {'id':'r2','name':'fwd contact@example.com','enabled':True,'priority':4,
             'matchers':literal('contact@example.com'),'actions':[{'type':'forward','value':['owner@example.net']}]}]
        if registered:
            self.fixtures['/accounts/'+self.account+'/email/routing/addresses?per_page=50&page=1']['result'].append(
                {'email':self.NEW,'verified':verified})
        updated = dict(self.rule, actions=[{'type':'forward','value':[self.NEW]}])
        self.fixtures['PUT '+self.rules_path+'/r1'] = {'success':True,'result':updated}
        self.fixtures[self.rules_path+'/r1'] = {'success':True,'result':updated}
        self.fixtures['POST /accounts/'+self.account+'/email/routing/addresses'] = {
            'success':True,'result':{'email':self.NEW,'verified':None}}
        self.payloads = self.directory / 'payloads'
        self.server.payloads = str(self.payloads)
        self.save_responses()

    def test_an_interrupt_during_the_change_says_that_the_outcome_is_unknown(self):
        import pty
        for slow, said in (('PUT', True), ('GET '+'r1', True), ('GET', False)):  # the change, its read-back, a read
            with self.subTest(slow=slow):
                self.forward_fixtures()
                reached, release, answer = threading.Event(), threading.Event(), self.server.answer
                def held(method, path, *args):
                    if method == slow.split()[0] and path.endswith(slow.partition(' ')[2]):
                        reached.set()
                        release.wait(10)
                        return None, None  # nobody waits for the answer any more
                    return answer(method, path, *args)
                self.server.answer = held
                master, slave = pty.openpty()
                try:
                    os.write(master, b'y\n')
                    proc = subprocess.Popen([str(BIN), 'forward', 'hello', '--destination', self.NEW], stdin=slave,
                                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=self.env)
                    self.assertTrue(reached.wait(10))
                    proc.send_signal(signal.SIGINT)
                    _, err = proc.communicate(timeout=10)
                finally:
                    release.set()
                    os.close(slave)
                    os.close(master)
                self.assertEqual(proc.returncode, 130, err)
                unknown = 'its outcome is unknown — check with cmail list before retrying'
                self.assertIn(unknown, err) if said else self.assertNotIn('unknown', err)

    def tty_forward(self, *args, answer='y\n', env=None):
        return self.tty_run('forward', *args, answer=answer, env=env)

    def tty_run(self, *args, answer='y\n', env=None):
        """Run cmail with terminal stdin fed `answer`; capture both result streams."""
        import pty
        settings = dict(self.env); settings.update(env or {})
        master, slave = pty.openpty()
        try:
            proc = subprocess.Popen([str(BIN), *args], stdin=slave,
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=settings)
            os.write(master, answer.encode())
            out, err = proc.communicate(timeout=15)
        finally:
            os.close(slave)
            os.close(master)
        return subprocess.CompletedProcess(proc.args, proc.returncode, out, err)

    def writes(self):
        calls = self.calls.read_text() if self.calls.exists() else ''
        return [line.split(' ')[0]+' '+line.split(' ')[1] for line in calls.splitlines() if not line.startswith('GET ')]

    def sent(self):
        if not self.payloads.exists():
            return []
        return [json.loads(line) for line in self.payloads.read_text().splitlines()]

    def test_forward_verified_destination_updates_rule_and_config(self):
        self.forward_fixtures()
        self.config.write_text(FIXTURE.replace('ADDRESSES=hello,contact', 'ADDRESSES=hello'))
        result = self.tty_forward('hello', '--destination', self.NEW)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.writes(), ['PUT '+self.rules_path+'/r1'])
        self.assertEqual(self.sent(), [{'method':'PUT','path':self.rules_path+'/r1','body':{
            'name':'fwd hello@example.com','enabled':True,'priority':3,
            'matchers':[{'type':'literal','field':'to','value':'hello@example.com'}],
            'actions':[{'type':'forward','value':[self.NEW]}]}}])
        calls = self.calls.read_text()
        self.assertGreater(calls.index('GET '+self.rules_path+'/r1 '), calls.index('PUT '+self.rules_path+'/r1 '))
        self.assertIn('hello@example.com: owner@example.net -> new@example.org', result.stderr)
        self.assertIn('hello@example.com now forwards to new@example.org (was owner@example.net)', result.stdout)
        self.assertIn('Test it: from a DIFFERENT mailbox (not new@example.org), send to hello@example.com', result.stdout)
        config = self.config.read_text()
        self.assertIn("DEST_EMAIL='new@example.org'", config)
        self.assertNotIn('owner@example.net', config)
        self.assertIn('ADDRESSES=hello\n', config)
        self.assertEqual(self.config.stat().st_mode & 0o777, 0o600)
        self.assertNotIn('synthetic-token', result.stdout+result.stderr)

    def test_forward_full_address_and_case_insensitive_match(self):
        self.forward_fixtures()
        self.fixtures['/accounts/'+self.account+'/email/routing/addresses?per_page=50&page=1']['result'][-1]['email'] = 'New@Example.org'
        self.fixtures[self.rules_path+'?per_page=50&page=1']['result'][0]['matchers'][0]['value'] = 'Hello@Example.com'
        self.fixtures[self.rules_path+'/r1']['result']['actions'] = [{'type':'forward','value':['New@Example.org']}]
        self.fixtures[self.rules_path+'/r1']['result']['matchers'][0]['value'] = 'Hello@Example.com'
        self.save_responses()
        result = self.tty_forward('hello@EXAMPLE.com', '--destination', self.NEW)
        self.assertEqual(result.returncode, 0, result.stderr)
        body = self.sent()[0]['body']
        self.assertEqual(body['actions'], [{'type':'forward','value':['New@Example.org']}])
        self.assertEqual(body['matchers'][0]['value'], 'Hello@Example.com')

    def test_forward_keeps_dest_email_when_other_addresses_differ(self):
        self.forward_fixtures()
        before = self.config.read_bytes()
        result = self.tty_forward('hello', '--destination', self.NEW)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.writes(), ['PUT '+self.rules_path+'/r1'])
        self.assertEqual(self.config.read_bytes(), before)
        self.assertIn('DEST_EMAIL in the configuration stays owner@example.net because these configured addresses '
                      'forward elsewhere: contact@example.com.',
                      result.stderr)
        self.assertIn('report them as conflicting', result.stderr)

    def test_forward_declined_writes_nothing(self):
        self.forward_fixtures()
        before = self.config.read_bytes()
        result = self.tty_forward('hello', '--destination', self.NEW, answer='n\n')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.writes(), [])
        self.assertEqual(self.config.read_bytes(), before)
        self.assertIn('nothing was changed; hello@example.com still forwards to owner@example.net', result.stderr)

    def test_forward_unregistered_destination_registers_and_keeps_rule(self):
        self.forward_fixtures(registered=False)
        before = self.config.read_bytes()
        result = self.tty_forward('hello', '--destination', self.NEW)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.writes(), ['POST /accounts/'+self.account+'/email/routing/addresses'])
        self.assertEqual(self.sent()[0]['body'], {'email':self.NEW})
        self.assertEqual(self.config.read_bytes(), before)
        for text in ('Register new@example.org', 'new@example.org registered',
                     'click the Cloudflare verification link', 'check Spam',
                     "rerun: cmail forward hello@example.com --destination 'new@example.org'.",
                     'hello@example.com is unchanged and still forwards to owner@example.net'):
            self.assertIn(text, result.stderr)

    def test_forward_unregistered_destination_declined(self):
        self.forward_fixtures(registered=False)
        result = self.tty_forward('hello', '--destination', self.NEW, answer='n\n')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.writes(), [])
        self.assertIn('still forwards to owner@example.net', result.stderr)

    def test_forward_pending_destination_gives_next_step(self):
        self.forward_fixtures(verified=None)
        before = self.config.read_bytes()
        result = self.tty_forward('hello', '--destination', self.NEW, '--domain', 'example.com')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.writes(), [])
        self.assertEqual(self.config.read_bytes(), before)
        for text in ('new@example.org is registered but not verified yet', 'Destination addresses',
                     "rerun: cmail forward hello@example.com --destination 'new@example.org' --domain example.com.",
                     'hello@example.com is unchanged and still forwards to owner@example.net'):
            self.assertIn(text, result.stderr)

    def test_forward_same_destination_is_noop(self):
        self.forward_fixtures()
        result = self.tty_forward('hello', '--destination', 'OWNER@example.net')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.writes(), [])
        self.assertIn('hello@example.com already forwards to owner@example.net; nothing changed.', result.stdout)

    def test_forward_refuses_missing_or_unsupported_rules(self):
        literal = lambda value: [{'type':'literal','field':'to','value':value}]
        cases = {
            'missing': ([], 'has no forwarding rule'),
            'two rules': ([{'id':'a','enabled':True,'matchers':literal('hello@example.com'),
                            'actions':[{'type':'forward','value':['owner@example.net']}]}]*2, 'Existing rules were not changed'),
            'two destinations': ([{'id':'a','enabled':True,'matchers':literal('hello@example.com'),
                                   'actions':[{'type':'forward','value':['owner@example.net','x@example.net']}]}], 'Existing rules were not changed'),
            'drop action': ([{'id':'a','enabled':True,'matchers':literal('hello@example.com'),
                              'actions':[{'type':'drop'}]}], 'Existing rules were not changed'),
            'worker managed': ([{'id':'a','enabled':True,'source':'wrangler','matchers':literal('hello@example.com'),
                                 'actions':[{'type':'forward','value':['owner@example.net']}]}], 'Existing rules were not changed'),
        }
        for name, (rules, message) in cases.items():
            with self.subTest(case=name):
                self.forward_fixtures()
                self.fixtures[self.rules_path+'?per_page=50&page=1']['result'] = rules
                self.save_responses()
                if self.calls.exists():
                    self.calls.unlink()
                result = self.tty_forward('hello', '--destination', self.NEW)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(self.writes(), [])
                self.assertIn(message, result.stderr)

    def test_forward_refuses_zone_of_another_domain(self):
        self.forward_fixtures()
        self.config.write_text(FIXTURE+'CF_ZONE_ID='+self.zone+'\n')
        self.fixtures['/zones/'+self.zone]['result']['name'] = 'wrong.example'
        self.save_responses()
        result = self.tty_forward('hello', '--destination', self.NEW)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.writes(), [])
        self.assertIn('nothing was changed', result.stderr)

    def test_forward_other_domain_never_writes_config(self):
        self.forward_fixtures()
        other = 'c'*32
        rule = {'id':'o1','enabled':True,'matchers':[{'type':'literal','field':'to','value':'sales@example.org'}],
                'actions':[{'type':'forward','value':['owner@example.net']}]}
        self.fixtures['/zones?name=example.org'] = {'success':True,'result':[{'id':other,'name':'example.org'}]}
        self.fixtures['/zones/'+other] = {'success':True,'result':{'id':other,'name':'example.org','status':'active',
                                                                 'account':{'id':self.account}}}
        self.fixtures['/zones/'+other+'/email/routing/rules?per_page=50&page=1'] = {'success':True,'result':[rule]}
        self.fixtures['PUT /zones/'+other+'/email/routing/rules/o1'] = {'success':True,'result':{}}
        self.fixtures['/zones/'+other+'/email/routing/rules/o1'] = {'success':True,'result':
            dict(rule, actions=[{'type':'forward','value':[self.NEW]}])}
        self.save_responses()
        self.config.write_text(FIXTURE.replace('ADDRESSES=hello,contact', 'ADDRESSES=sales'))
        before = self.config.read_bytes()
        result = self.tty_forward('sales@example.org', '--destination', self.NEW, '--domain', 'example.org')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.writes(), ['PUT /zones/'+other+'/email/routing/rules/o1'])
        self.assertEqual(self.config.read_bytes(), before)
        self.assertIn('configuration not changed', result.stderr)

    def test_forward_rejects_address_on_another_domain(self):
        result = self.tty_forward('hello@example.org', '--destination', self.NEW)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn('not on example.com', result.stderr)
        self.assertFalse(self.calls.exists())

    def test_forward_rejects_local_part_with_misplaced_dots(self):
        for address in ['hello.', 'first..last', '.hello', 'hello.@example.com']:
            with self.subTest(address=address):
                result = self.tty_forward(address, '--destination', self.NEW)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn('ADDRESS must be a local part', result.stderr)
                self.assertFalse(self.calls.exists())

    def test_forward_requires_terminal(self):
        self.forward_fixtures()
        result = self.invoke('forward', 'hello', '--destination', self.NEW, input='')
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn('requires terminal input', result.stderr)
        self.assertFalse(self.calls.exists())

    def test_forward_read_back_mismatch_fails(self):
        self.forward_fixtures()
        self.config.write_text(FIXTURE.replace('ADDRESSES=hello,contact', 'ADDRESSES=hello'))
        self.fixtures[self.rules_path+'/r1'] = {'success':True,'result':self.rule}
        self.save_responses()
        before = self.config.read_bytes()
        result = self.tty_forward('hello', '--destination', self.NEW)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.writes(), ['PUT '+self.rules_path+'/r1'])
        self.assertIn('does not read back as forwarding to new@example.org', result.stderr)
        self.assertEqual(self.config.read_bytes(), before)

    def test_forward_disabled_rule_stays_disabled(self):
        self.forward_fixtures()
        self.fixtures[self.rules_path+'?per_page=50&page=1']['result'][0]['enabled'] = False
        self.save_responses()
        result = self.tty_forward('hello', '--destination', self.NEW)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIs(self.sent()[0]['body']['enabled'], False)
        self.assertIn('is disabled and stays disabled', result.stderr)
        self.assertIn('The disabled rule for hello@example.com now points to new@example.org (was owner@example.net); '
                      'it remains disabled.', result.stdout)
        self.assertNotIn('now forwards', result.stdout + result.stderr)
        self.assertNotIn('Test it', result.stdout)

    def test_forward_destination_output_matches_v0_6_0(self):
        # Captured from the released v0.6.0 binary: --destination must not change when
        # saved inboxes do. Run with CMAIL_BIN set to that binary to check the capture.
        ONE = FIXTURE.replace('ADDRESSES=hello,contact', 'ADDRESSES=hello')
        zone, account = 'a'*32, 'b'*32
        rules = '/zones/'+zone+'/email/routing/rules'
        checked = ['GET /zones?name=example.com', 'GET /zones/'+zone, 'GET '+rules+'?per_page=50&page=1',
                   'GET /accounts/'+account+'/email/routing/addresses?per_page=50&page=1']
        changed = checked + ['PUT '+rules+'/r1', 'GET '+rules+'/r1']
        cases = {
            'success': (ONE, {}, ('hello', '--destination', self.NEW), 'y\n', changed, 0,
             ('hello@example.com now forwards to new@example.org (was owner@example.net)\n'
             'Test it: from a DIFFERENT mailbox (not new@example.org), send to hello@example.com and check '
             'delivery (including Spam).\n'),
             ('hello@example.com: owner@example.net -> new@example.org\n'
             ' ? Change where hello@example.com forwards? [y/N]  ● saved DEST_EMAIL=new@example.org: every '
             'configured address now forwards there\n')),
            'several': (FIXTURE, {}, ('Hello', '--destination', self.NEW), 'y\n', changed, 0,
             ('Hello@example.com now forwards to new@example.org (was owner@example.net)\n'
             'Test it: from a DIFFERENT mailbox (not new@example.org), send to Hello@example.com and check '
             'delivery (including Spam).\n'),
             ('Hello@example.com: owner@example.net -> new@example.org\n'
             ' ? Change where Hello@example.com forwards? [y/N]  ▲ DEST_EMAIL in the configuration stays '
             'owner@example.net because these configured addresses forward elsewhere: contact@example.com. cmail '
             'setup checks every address against DEST_EMAIL, so it will report them as conflicting until all '
             'addresses forward to one inbox (use cmail forward for each)\n')),
            'pending': (FIXTURE, {'verified': None}, ('hello', '--destination', self.NEW, '--domain', 'example.com'), 'y\n', checked, 1,
             '',
             ('✗ error: new@example.org is registered but not verified yet — click the Cloudflare verification link '
             'in new@example.org\'s inbox (check Spam; resend it from Cloudflare > example.com > Email > Email '
             'Routing > Destination addresses), then rerun: cmail forward hello@example.com --destination '
             '\'new@example.org\' --domain example.com. hello@example.com is unchanged and still forwards to '
             'owner@example.net\n')),
            'unregistered': (FIXTURE, {'registered': False}, ('hello', '--destination', self.NEW), 'y\n', checked + ['POST /accounts/'+account+'/email/routing/addresses'], 1,
             '',
             (' ▲ new@example.org is not a Cloudflare destination address yet; Cloudflare forwards only to verified '
             'destinations\n'
             ' ? Register new@example.org and send Cloudflare\'s verification email to it? [y/N]  ▲ new@example.org '
             'registered — click the Cloudflare verification link in new@example.org\'s inbox (check Spam), then '
             'rerun: cmail forward hello@example.com --destination \'new@example.org\'. hello@example.com is unchanged '
             'and still forwards to owner@example.net\n')),
            'declined': (FIXTURE, {}, ('hello', '--destination', self.NEW), 'n\n', checked, 1,
             '',
             ('hello@example.com: owner@example.net -> new@example.org\n'
             ' ? Change where hello@example.com forwards? [y/N] ✗ error: cancelled — nothing was changed; '
             'hello@example.com still forwards to owner@example.net\n')),
            'noop': (FIXTURE, {}, ('hello', '--destination', 'OWNER@example.net'), 'y\n', checked[:3], 0,
             ('hello@example.com already forwards to owner@example.net; nothing changed.\n'),
             ''),
        }
        for name, (config, fixtures, args, answer, calls, code, out, err) in cases.items():
            with self.subTest(case=name):
                self.forward_fixtures(**fixtures)
                self.config.write_text(config)
                self.calls.unlink(missing_ok=True)
                result = self.tty_forward(*args, answer=answer)
                self.assertEqual(result.stdout, out)
                self.assertEqual(result.stderr, err)
                self.assertEqual(result.returncode, code)
                self.assertEqual([line.strip() for line in self.calls.read_text().splitlines()], calls)

    def test_forward_refuses_a_destination_that_is_not_an_email(self):
        self.forward_fixtures()
        before = self.config.read_bytes()
        for inbox in ('new', 'new@example', '@example.org', 'new@@example.org', 'new @example.org', '<new@example.org>'):
            with self.subTest(inbox=inbox):
                result = self.tty_forward('hello', '--destination', inbox)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertIn('--destination must be an email address such as you@example.net', result.stderr)
        self.assertEqual(self.config.read_bytes(), before)
        self.assertFalse(self.calls.exists())

    def test_forward_accepts_a_destination_the_configuration_cannot_hold(self):
        for inbox in ("o'brien@example.net", 'jürgen@exämple.de'):
            with self.subTest(inbox=inbox):
                self.forward_fixtures()
                self.destinations((inbox, '2026-02-01T00:00:00Z'))
                self.rule_forwards('owner@example.net', inbox)
                result = self.tty_forward('hello', '--destination', inbox)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('hello@example.com now forwards to '+inbox+' (was owner@example.net)', result.stdout)
                self.assertEqual(self.sent()[-1]['body']['actions'], [{'type':'forward','value':[inbox]}])

    def test_forward_rerun_hint_can_be_pasted_for_every_accepted_inbox(self):
        for inbox in (self.NEW, "o'brien@example.net", '$a&b`c@example.net', '-x@example.net'):
            with self.subTest(inbox=inbox):
                self.forward_fixtures(registered=False)
                self.destinations((inbox, None))
                first = self.tty_forward('hello', '--destination='+inbox)
                self.assertEqual(first.returncode, 1, first.stderr)
                hint = first.stderr.split('then rerun: ')[1].split('. hello@example.com is unchanged')[0]
                # A real shell parses the hint, as when it is pasted.
                pasted = subprocess.run(['sh', '-c', 'cmail() { printf "%s\\n" "$@"; }\n'+hint],
                                        text=True, capture_output=True, timeout=5)
                self.assertEqual((pasted.returncode, pasted.stderr), (0, ''), hint)
                again = self.tty_run(*pasted.stdout.splitlines())
                self.assertEqual(again.returncode, 1, again.stderr)
                self.assertIn(inbox+' is registered but not verified yet', again.stderr)
        self.assertEqual(self.writes(), [])

    def test_forward_explains_a_dest_email_the_configuration_cannot_hold(self):
        base = FIXTURE.replace('ADDRESSES=hello,contact', 'ADDRESSES=hello')
        for config, shown in ((base, 'owner@example.net'), (base.replace('DEST_EMAIL=owner@example.net\n', ''), 'unset')):
            with self.subTest(shown=shown):
                self.forward_fixtures()
                self.destinations(("o'brien@example.net", '2026-02-01T00:00:00Z'))
                self.rule_forwards('owner@example.net', "o'brien@example.net")
                self.config.write_text(config)
                result = self.tty_forward('hello', '--destination', "o'brien@example.net")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("the configuration cannot hold o'brien@example.net, so DEST_EMAIL stays "+shown+'. '
                              'cmail setup needs every configured address to forward to DEST_EMAIL, so it will stop '
                              'until they forward to an inbox the configuration can hold\n', result.stderr)
                self.assertNotIn('config set', result.stderr)
                self.assertEqual(self.config.read_text(), config)

    def test_forward_says_how_to_set_dest_email_after_a_failed_write(self):
        self.forward_fixtures()
        locked = self.directory / 'locked'
        locked.mkdir()
        config = locked / 'config.env'
        config.write_text(FIXTURE.replace('ADDRESSES=hello,contact', 'ADDRESSES=hello'))
        config.chmod(0o600)
        before = config.read_bytes()
        locked.chmod(0o500)
        self.addCleanup(locked.chmod, 0o700)
        result = self.tty_forward('hello', '--destination', self.NEW, env={'ENV_FILE': str(config)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('could not save DEST_EMAIL=new@example.org; set it with '
                      f"cmail --config '{config}' config set DEST_EMAIL new@example.org\n", result.stderr)
        result = self.tty_forward('hello', '--destination', self.NEW, '-c', str(config))
        self.assertEqual(result.returncode, 0, result.stderr)
        hint = result.stderr.split('could not save DEST_EMAIL=new@example.org; set it with ')[1].splitlines()[0]
        self.assertEqual(shlex.split(hint), ['cmail', '--config', str(config), 'config', 'set', 'DEST_EMAIL', self.NEW])
        self.assertEqual(config.read_bytes(), before)

    def test_forward_and_list_agree_on_an_inbox_listed_twice(self):
        # Cloudflare lists new@example.org twice with different states: the last one counts.
        for first, last, state, code in ((None, '2026-02-01T00:00:00Z', 'verified', 0),
                                         ('2026-02-01T00:00:00Z', None, 'unverified', 1)):
            with self.subTest(state=state):
                self.forward_fixtures(verified=first)
                self.destinations(('NEW@Example.org', last))
                # contact@ already forwards to the inbox, so cmail list shows its state.
                self.fixtures[self.rules_path+'?per_page=50&page=1']['result'][1]['actions'][0]['value'] = [self.NEW]
                self.fixtures[self.rules_path+'/catch_all'] = {'success':True,'result':None}
                self.rule_forwards('owner@example.net', 'NEW@Example.org')
                self.save_inboxes('hello@example.com:owner@example.net,new@example.org')
                listed = self.invoke('list', '--format=json')
                self.assertEqual(listed.returncode, 0, listed.stderr)
                contact = json.loads(listed.stdout)['data']['addresses'][0]
                self.assertEqual(contact['actions'][0]['destinations'], [{'email':self.NEW,'state':state}])
                saved = self.tty_forward('hello', answer='n\n')
                self.assertIn('new@example.org ('+state+')', saved.stderr)
                result = self.tty_forward('hello', '--destination', self.NEW)
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertEqual('is registered but not verified yet' in result.stderr, state == 'unverified')

    THIRD = 'third@example.org'

    def save_inboxes(self, value, config=FIXTURE):
        self.config.write_text(config+"SAVED_INBOXES='"+value+"'\n")

    def saved_value(self):
        return [line for line in self.config.read_text().splitlines() if line.startswith('SAVED_INBOXES=')]

    def rule_forwards(self, old, new):
        """The rule lists as forwarding to `old`; a PUT to `new` is accepted and reads back."""
        self.fixtures[self.rules_path+'?per_page=50&page=1']['result'][0]['actions'] = [{'type':'forward','value':[old]}]
        updated = {'success':True,'result':dict(self.rule, actions=[{'type':'forward','value':[new]}])}
        self.fixtures['PUT '+self.rules_path+'/r1'] = self.fixtures[self.rules_path+'/r1'] = updated
        self.save_responses()

    def destinations(self, *more):
        self.fixtures['/accounts/'+self.account+'/email/routing/addresses?per_page=50&page=1']['result'].extend(
            {'email':email,'verified':verified} for email, verified in more)
        self.save_responses()

    def test_forward_save_keeps_every_inbox_and_changes_no_rule(self):
        self.forward_fixtures()
        result = self.tty_forward('hello', '--save', self.NEW, answer='')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, 'Saved inboxes for hello@example.com: owner@example.net (active), new@example.org\n'
                                        'new@example.org is verified.\n'
                                        'Switch with: cmail forward hello@example.com\n')
        self.assertEqual(result.stderr, '')
        result = self.tty_forward('hello', '--save', self.THIRD, answer='')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('third@example.org is unregistered in Cloudflare.', result.stdout)
        self.assertIn('until then mail keeps going to owner@example.net.', result.stdout)
        self.assertEqual(self.config.read_text(),
                         FIXTURE+"SAVED_INBOXES='hello@example.com:owner@example.net,new@example.org,third@example.org'\n")
        self.assertEqual(self.config.stat().st_mode & 0o777, 0o600)
        result = self.tty_forward('hello', answer='\n')
        self.assertIn('Saved inboxes for hello@example.com:\n'
                      '  *  owner@example.net (verified), active\n'
                      '  1) new@example.org (verified)\n'
                      '  2) third@example.org (unregistered)\n', result.stderr)
        self.assertEqual(self.writes(), [])

    def test_forward_save_current_or_already_saved_inbox(self):
        self.forward_fixtures()
        result = self.tty_forward('hello', '--save', 'owner@example.net', answer='')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, 'Saved inboxes for hello@example.com: owner@example.net (active)\n'
                                        'Save another inbox to switch to: cmail forward hello@example.com --save EMAIL\n')
        before = self.config.read_bytes()
        result = self.tty_forward('hello', '--save', 'OWNER@example.net', answer='')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, 'OWNER@example.net is already saved for hello@example.com; nothing changed.\n')
        self.assertEqual(self.config.read_bytes(), before)

    def test_forward_repeat_save_adds_missing_current_inbox(self):
        self.forward_fixtures()
        self.save_inboxes('hello@example.com:NEW@example.org contact@example.com:third@example.org')
        result = self.tty_forward('hello', '--save', self.NEW, answer='')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.saved_value(), ["SAVED_INBOXES='hello@example.com:NEW@example.org,owner@example.net contact@example.com:third@example.org'"])
        self.assertIn('owner@example.net (active)', result.stdout)
        before = self.config.read_bytes()
        again = self.tty_forward('hello', '--save', self.NEW, answer='')
        self.assertIn('nothing changed', again.stdout)
        self.assertEqual(self.config.read_bytes(), before)
        self.assertEqual(self.writes(), [])

    def test_forward_prints_the_command_to_rerun_on_one_line_at_any_width(self):
        self.forward_fixtures(verified=None)
        for columns in ('60', '80', '90', '100', '120'):
            styled = {'FORCE_COLOR': '1', 'NO_COLOR': '1', 'COLUMNS': columns}
            result = self.tty_run('forward', 'hello', '--destination', self.NEW, env=styled)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(f"cmail forward hello@example.com --destination '{self.NEW}'. ", result.stderr.replace('.\n', '. '))

    def test_forward_hints_reuse_explicit_config(self):
        self.forward_fixtures(verified=None)
        other = self.directory / "Sam's work config.env"
        other.write_text(FIXTURE)
        other.chmod(0o600)
        before = self.config.read_bytes()
        save = self.tty_forward('hello', '--save', self.NEW, '-c', str(other), '--domain', 'example.com', answer='')
        self.assertEqual(save.returncode, 0, save.stderr)
        hint = save.stdout.split('Switch with: ')[1].strip()
        command = shlex.split(hint)
        self.assertEqual(command, ['cmail', '--config', str(other), 'forward', 'hello@example.com', '--domain', 'example.com'])
        pending = self.tty_run(*command[1:])
        self.assertEqual(pending.returncode, 1, pending.stderr)
        self.assertIn('then rerun: '+hint+'.', pending.stderr)
        self.assertEqual(self.config.read_bytes(), before)
        self.assertEqual(self.writes(), [])

    def test_forward_destination_rerun_hint_reuses_explicit_config(self):
        other = self.directory / "Sam's work config.env"
        other.write_text(FIXTURE)
        other.chmod(0o600)
        for registered in (False, True):
            with self.subTest(registered=registered):
                self.forward_fixtures(verified=None, registered=registered)
                result = self.tty_forward('hello', '--destination', self.NEW, '-c', str(other))
                self.assertEqual(result.returncode, 1, result.stderr)
                hint = result.stderr.split('then rerun: ')[1].split('. hello@example.com is unchanged')[0]
                self.assertEqual(shlex.split(hint), ['cmail', '--config', str(other), 'forward', 'hello@example.com',
                                                     '--destination', self.NEW])

    def test_forward_names_an_explicit_config_in_every_message(self):
        other = self.directory / "Sam's work config.env"
        prefix = 'cmail --config '+"'"+str(other).replace("'", "'\\''")+"'"
        alone = FIXTURE.replace('ADDRESSES=hello,contact', 'ADDRESSES=hello')
        zones = '/zones?name=example.com'
        rules = '/zones/'+'a'*32+'/email/routing/rules?per_page=50&page=1'
        obrien = "o'brien@example.net"
        to_new = ('--destination', self.NEW)
        cases = {
            'no domain': ('CLOUDFLARE_API_TOKEN=synthetic-token\n', {}, to_new, 3, 'are required; run cmail setup first\n'),
            'wrong zone': (FIXTURE+'CF_ZONE_ID='+'a'*32+'\n', {'/zones/'+'a'*32: {'success':True,'result':{'name':'wrong.example'}}}, to_new, 1,
                           'check CF_ZONE_ID in cmail config and the Cloudflare dashboard\n'),
            'zone not found': (FIXTURE, {zones: {'success':True,'result':[]}}, to_new, 1,
                               'zone for example.com not uniquely found; check Cloudflare token resources and cmail setup\n'),
            'zone without id': (FIXTURE, {zones: {'success':True,'result':[{'name':'example.com'}]}}, to_new, 1,
                                'zone for example.com not uniquely found; check Cloudflare token resources and cmail setup\n'),
            'rate limit': (FIXTURE, {zones: {'success':False,'errors':[{'message':'slow down'}],'_status':429}}, to_new, 1,
                           'Cloudflare rate limit reached — wait before rerunning cmail setup\n'),
            'no rule': (FIXTURE, {rules: {'success':True,'result':[]}}, to_new, 1,
                        'Create it first: add hello to ADDRESSES and run cmail setup\n'),
            'others differ': (FIXTURE, {}, to_new, 0,
                              'forward elsewhere: contact@example.com. cmail setup checks every address against DEST_EMAIL, so it will '
                              'report them as conflicting until all addresses forward to one inbox (use cmail forward for each)\n'),
            'others differ after a switch': (
                FIXTURE+"SAVED_INBOXES='hello@example.com:owner@example.net,new@example.org'\n", {}, (), 0,
                'DEST_EMAIL stays owner@example.net; cmail setup stops until every configured address forwards to one inbox\n'),
            'inbox config cannot hold': (alone, {}, ('--destination', obrien), 0,
                                         'so DEST_EMAIL stays owner@example.net. cmail setup needs every configured address to forward to '
                                         'DEST_EMAIL, so it will stop until they forward to an inbox the configuration can hold\n'),
        }
        for name, (config, responses, args, code, message) in cases.items():
            with self.subTest(case=name):
                self.forward_fixtures()
                if obrien in args:
                    self.destinations((obrien, '2026-02-01T00:00:00Z'))
                    self.rule_forwards('owner@example.net', obrien)
                self.fixtures.update(responses)
                self.save_responses()
                for path in (self.config, other):
                    path.write_text(config)
                    path.chmod(0o600)
                default = self.tty_forward('hello', *args)
                self.assertEqual(default.returncode, code, default.stderr)
                self.assertIn(message, default.stderr)
                self.assertNotIn('--config', default.stderr)
                explicit = self.tty_forward('hello', *args, '-c', str(other))
                self.assertEqual(explicit.returncode, code, explicit.stderr)
                message = message.replace('cmail ', prefix+' ').replace(' forward for each', ' forward ADDRESS for each')
                self.assertIn(message, explicit.stderr)
                self.assertNotRegex(explicit.stderr, 'cmail (setup|forward)')

    def test_forward_disabled_saved_destination_is_not_active(self):
        self.forward_fixtures(verified=None)
        self.rule['enabled'] = False
        self.save_responses()
        save = self.tty_forward('hello', '--save', self.NEW, answer='')
        self.assertEqual(save.returncode, 0, save.stderr)
        self.assertIn('owner@example.net (configured, rule disabled)', save.stdout)
        self.assertNotIn('mail keeps going', save.stdout)
        pending = self.tty_forward('hello')
        self.assertEqual(pending.returncode, 1, pending.stderr)
        self.assertIn('verification link', pending.stderr)
        self.assertIn('configured, rule disabled', pending.stderr)
        for result in (save, pending):
            self.assertIn('is disabled and stays disabled', result.stderr)
            self.assertNotIn('active', result.stdout + result.stderr)
            self.assertNotIn('still forwards', result.stderr)
        self.assertEqual(self.writes(), [])

    def test_forward_saved_switch_keeps_disabled_rule_disabled(self):
        self.forward_fixtures()
        self.rule['enabled'] = False
        self.rule_forwards('owner@example.net', self.NEW)
        self.save_inboxes('hello@example.com:owner@example.net,new@example.org', FIXTURE.replace('hello,contact', 'hello'))
        result = self.tty_forward('hello')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIs(self.sent()[0]['body']['enabled'], False)
        self.assertIn('now points to new@example.org', result.stdout)
        self.assertNotIn('now forwards', result.stdout + result.stderr)
        self.assertNotIn('Test it:', result.stdout)

    def test_forward_save_keeps_other_entries_and_folds_the_address(self):
        self.forward_fixtures()
        self.save_inboxes('sales@example.org:a@example.net Hello@Example.com:owner@example.net')
        result = self.tty_forward('HELLO', '--save', self.NEW, answer='')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.saved_value(), ["SAVED_INBOXES='sales@example.org:a@example.net "
                                              "hello@example.com:owner@example.net,new@example.org'"])

    def test_forward_save_refusals_come_before_any_request(self):
        self.forward_fixtures()
        missing = {'ENV_FILE': str(self.directory / 'missing.env'), 'DOMAIN': 'example.com',
                   'CLOUDFLARE_API_TOKEN': 'synthetic-token'}
        before = self.config.read_bytes()
        for inbox, env, code, message in (
                ("o'brien@example.net", {}, 2, '--save must be an email address'),
                ('not-an-email', {}, 2, '--save must be an email address'),
                (self.NEW, {'SAVED_INBOXES': ''}, 3, 'unset SAVED_INBOXES in the environment'),
                (self.NEW, {'SAVED_INBOXES': 'hello@example.com:a@example.net'}, 3, 'unset SAVED_INBOXES in the environment'),
                (self.NEW, missing, 3, f"missing.env with cmail --config '{missing['ENV_FILE']}' --domain example.com config init")):
            with self.subTest(inbox=inbox, env=env):
                result = self.tty_forward('hello', '--save', inbox, env=env)
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertIn(message, result.stderr)
        self.assertEqual(self.config.read_bytes(), before)
        self.assertFalse((self.directory / 'missing.env').exists())
        self.assertFalse(self.calls.exists())

    def test_forward_save_skips_a_current_inbox_it_cannot_store(self):
        self.forward_fixtures()
        self.rule_forwards("o'brien@example.net", self.NEW)
        result = self.tty_forward('hello', '--save', self.NEW, answer='')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.saved_value(), ["SAVED_INBOXES='hello@example.com:new@example.org'"])
        self.assertIn("o'brien@example.net cannot be saved. To return to it, run: "
                      "cmail forward hello@example.com --destination 'o'\\''brien@example.net'\n", result.stderr)
        self.assertEqual(self.writes(), [])

    def test_forward_switches_to_the_other_saved_inbox(self):
        self.forward_fixtures()
        self.save_inboxes('hello@example.com:owner@example.net,new@example.org')
        before = self.config.read_bytes()
        result = self.tty_forward('hello')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.writes(), ['PUT '+self.rules_path+'/r1'])
        self.assertEqual(self.sent()[0]['body']['actions'], [{'type':'forward','value':[self.NEW]}])
        self.assertIn('hello@example.com now forwards to new@example.org (was owner@example.net)', result.stdout)
        self.assertEqual(result.stderr, 'Saved inboxes for hello@example.com:\n'
                                        '  *  owner@example.net (verified), active\n'
                                        '     new@example.org (verified)\n'
                                        'hello@example.com: owner@example.net -> new@example.org\n'
                                        ' ? Change where hello@example.com forwards? [y/N] '
                                        '    DEST_EMAIL stays owner@example.net; cmail setup stops until every configured '
                                        'address forwards to one inbox\n')
        self.assertEqual(self.config.read_bytes(), before)

    def test_forward_switch_picks_among_several_by_number(self):
        self.forward_fixtures()
        self.destinations((self.THIRD, '2026-02-01T00:00:00Z'))
        self.rule_forwards('owner@example.net', self.THIRD)
        self.save_inboxes('hello@example.com:owner@example.net,new@example.org,third@example.org')
        for answer in ('\n', '0\n', '3\n', 'new@example.org\n', '2\nn\n'):
            with self.subTest(answer=answer):
                result = self.tty_forward('hello', answer=answer)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn('nothing was changed; hello@example.com still forwards to owner@example.net', result.stderr)
                self.assertEqual(self.writes(), [])
        result = self.tty_forward('hello', '--quiet', answer='2\ny\n')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('  2) third@example.org (verified)\n', result.stderr)
        self.assertEqual(self.sent()[0]['body']['actions'], [{'type':'forward','value':[self.THIRD]}])

    def test_forward_switch_and_back_follows_the_active_inbox(self):
        self.forward_fixtures()
        saved = 'hello@example.com:owner@example.net,new@example.org'
        self.save_inboxes(saved, FIXTURE.replace('ADDRESSES=hello,contact', 'ADDRESSES=hello'))
        # The rule spells the inbox in another case: it is still the saved, active one.
        for old, new in (('Owner@Example.net', self.NEW), (self.NEW, 'owner@example.net')):
            with self.subTest(old=old):
                self.rule_forwards(old, new)
                result = self.tty_forward('hello')
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('  *  '+old+' (verified), active\n     '+new+' (verified)\n', result.stderr)
                self.assertNotIn('not saved', result.stderr)
                self.assertEqual(self.sent()[-1]['body']['actions'], [{'type':'forward','value':[new]}])
                # With one configured address, DEST_EMAIL follows the switch.
                self.assertIn("DEST_EMAIL='"+new+"'\n", self.config.read_text())
        self.assertEqual(len(self.writes()), 2)
        self.assertEqual(self.saved_value(), ["SAVED_INBOXES='"+saved+"'"])

    def test_forward_switch_declined_writes_nothing(self):
        self.forward_fixtures()
        self.save_inboxes('hello@example.com:owner@example.net,new@example.org')
        before = self.config.read_bytes()
        result = self.tty_forward('hello', answer='n\n')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.writes(), [])
        self.assertEqual(self.config.read_bytes(), before)
        self.assertIn('cancelled — nothing was changed; hello@example.com still forwards to owner@example.net', result.stderr)

    def test_forward_saved_inbox_uses_last_matching_verification(self):
        self.forward_fixtures()
        self.destinations(('NEW@Example.org', None))
        saved = self.tty_forward('hello', '--save', self.NEW, answer='')
        self.assertEqual(saved.returncode, 0, saved.stderr)
        self.assertIn('new@example.org is unverified in Cloudflare', saved.stdout)
        before = self.config.read_bytes()
        result = self.tty_forward('hello')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn('new@example.org (unverified)', result.stderr)
        self.assertIn('verification link', result.stderr)
        self.assertEqual(self.writes(), [])
        self.assertEqual(self.config.read_bytes(), before)

    def test_forward_switch_to_unverified_inbox_keeps_the_rule(self):
        post = 'POST /accounts/'+'b'*32+'/email/routing/addresses'
        domain = ('--domain', 'example.com')
        for name, fixtures, args, answer, writes, texts in (
                ('pending', {'verified': None}, (), 'y\n', [],
                 ('new@example.org (unverified)', 'is registered but not verified yet', 'check Spam',
                  'then rerun: cmail forward hello@example.com. hello@example.com is unchanged and still forwards to owner@example.net')),
                ('pending with --domain', {'verified': None}, domain, 'y\n', [],
                 ('then rerun: cmail forward hello@example.com --domain example.com. hello@example.com is unchanged',)),
                ('unregistered', {'registered': False}, (), 'y\n', [post],
                 ('new@example.org (unregistered)', 'new@example.org registered', 'click the Cloudflare verification link',
                  'then rerun: cmail forward hello@example.com. hello@example.com is unchanged and still forwards to owner@example.net')),
                ('unregistered, declined', {'registered': False}, (), 'n\n', [],
                 ('nothing was changed; hello@example.com still forwards to owner@example.net',))):
            with self.subTest(case=name):
                self.forward_fixtures(**fixtures)
                self.save_inboxes('hello@example.com:owner@example.net,new@example.org')
                self.calls.unlink(missing_ok=True)
                before = self.config.read_bytes()
                result = self.tty_forward('hello', *args, answer=answer)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertEqual(self.writes(), writes)
                self.assertEqual(self.config.read_bytes(), before)
                for text in texts:
                    self.assertIn(text, result.stderr)

    def test_forward_switch_needs_another_saved_inbox(self):
        self.forward_fixtures()
        hint = 'run: cmail forward hello@example.com --save EMAIL'
        for saved, env, message in (
                ('contact@example.com:new@example.org', {}, 'To save one, '+hint),
                ('hello@example.com:OWNER@example.net', {}, 'To save one, '+hint),
                ('hello@example.com:new@example.org', {'SAVED_INBOXES': ''},
                 'To save one, unset SAVED_INBOXES in the environment (it overrides the configuration file), then '+hint)):
            with self.subTest(saved=saved, env=env):
                self.save_inboxes(saved)
                result = self.tty_forward('hello', env=env)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertIn('hello@example.com forwards to owner@example.net and has no other saved inbox. '+message,
                              result.stderr)
        self.assertEqual(self.writes(), [])

    def test_forward_switch_says_how_to_return_to_an_unsaved_inbox(self):
        saved = 'hello@example.com:new@example.org'
        save = 'run: cmail forward hello@example.com --save owner@example.net\n'
        unsaved = 'owner@example.net is not saved for hello@example.com. To switch back without typing it again, '
        for old, env, note, absent in (
                ('owner@example.net', {}, unsaved+save, 'unset'),
                ('owner@example.net', {'SAVED_INBOXES': saved},
                 unsaved+'unset SAVED_INBOXES in the environment (it overrides the configuration file), then '+save, '--destination'),
                ("o'brien@example.net", {}, "o'brien@example.net cannot be saved. To return to it, run: cmail forward "
                                            "hello@example.com --destination 'o'\\''brien@example.net'\n", '--save')):
            with self.subTest(old=old, env=env):
                self.forward_fixtures()
                self.rule_forwards(old, self.NEW)
                # The environment wins over the file, which holds no usable inbox in that case.
                self.save_inboxes('hello@example.com:'+old if env else saved)
                before = self.config.read_bytes()
                result = self.tty_forward('hello', env=env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(', active, not saved\n', result.stderr)
                self.assertTrue(result.stderr.endswith(note), result.stderr)
                self.assertNotIn(absent, result.stderr)
                self.assertEqual(self.config.read_bytes(), before)

    def test_forward_save_and_switch_on_another_domain(self):
        self.forward_fixtures()
        # The configured domain is another one, so the fixture zone is reached by --domain.
        # Without ENV_FILE, --domain alone can find another file later, so a run that has ENV_FILE names the file.
        for env, cmail in (({'ENV_FILE': ''}, 'cmail'), ({}, f"cmail --config '{self.config}'")):
            with self.subTest(env=env):
                self.config.write_text(FIXTURE.replace('DOMAIN=example.com', 'DOMAIN=example.org'))
                result = self.tty_forward('hello', '--save', self.NEW, '--domain', 'example.com', answer='', env=env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(f'Switch with: {cmail} forward hello@example.com --domain example.com\n', result.stdout)
                self.assertEqual(self.saved_value(), ["SAVED_INBOXES='hello@example.com:owner@example.net,new@example.org'"])
        before = self.config.read_bytes()
        result = self.tty_forward('hello', '--domain', 'example.com')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.writes(), ['PUT '+self.rules_path+'/r1'])
        self.assertEqual(self.config.read_bytes(), before)

    def test_forward_save_and_switch_require_terminal(self):
        self.forward_fixtures()
        self.save_inboxes('hello@example.com:owner@example.net,new@example.org')
        before = self.config.read_bytes()
        for args in (('hello',), ('hello', '--save', 'x@example.org')):
            with self.subTest(args=args):
                result = self.invoke('forward', *args, input='y\n')
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assertIn('requires terminal input', result.stderr)
        self.assertEqual(self.config.read_bytes(), before)
        self.assertFalse(self.calls.exists())

    def test_saved_inboxes_are_edited_and_cleared_with_config_set(self):
        self.save_inboxes('hello@example.com:owner@example.net,new@example.org')
        for value, code, saved in (('hello@example.com:owner@example.net', 0, 'hello@example.com:owner@example.net'),
                                   ('hello@example.com:', 3, 'hello@example.com:owner@example.net'), ('', 0, '')):
            with self.subTest(value=value):
                self.assertEqual(self.invoke('config', 'set', 'SAVED_INBOXES', value).returncode, code)
                result = self.invoke('config', 'show', '--format=json')
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout)['data']['settings']['SAVED_INBOXES'], saved)

    CONTEXTS=[(('',),'setup'),(('config',''),'set'),(('config','set',''),'DOMAIN'),
              (('config','set',''),'REGISTRAR'),(('setup','--'),'--registrar'),
              (('setup','--registrar',''),'godaddy'),(('setup','--registrar','godaddy','--'),'--dry-run'),
              (('--config','somepath','doctor','--'),'--offline'),
              (('status','--format',''),'json'),(('',),'list'),(('list','--'),'--domain'),
              (('',),'forward'),(('forward','--'),'--destination'),(('forward','--'),'--save'),(('forward','hello','--'),'--domain')]

    def completion(self, shell):
        result=self.invoke('completion',shell)
        self.assertEqual(result.returncode,0,result.stderr)
        path=self.directory/('cmail.'+shell)
        path.write_text(result.stdout)
        return path

    def test_completion_generation_offline(self):
        for shell in ('bash','zsh','fish'):
            result=self.invoke('completion',shell)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertIn('cmail',result.stdout)
            self.assertNotIn('synthetic-token',result.stdout)
            self.assertNotIn('\x1b',result.stdout)
        self.assertFalse(self.calls.exists())

    def test_bash_completion_contexts(self):
        file=self.completion('bash')
        script='. "$1"; shift; COMP_WORDS=(cmail "$@"); COMP_CWORD=$((${#COMP_WORDS[@]}-1)); _cmail cmail "${COMP_WORDS[COMP_CWORD]}" "${COMP_WORDS[COMP_CWORD-1]}"; printf "%s\\n" "${COMPREPLY[@]}"'
        for words,expected in self.CONTEXTS:
            result=subprocess.run(['bash','-c',script,'probe',str(file),*words],
                                   env=self.env,text=True,capture_output=True)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertIn(expected,result.stdout.split(),words)

    @unittest.skipUnless(shutil.which('zsh'), 'zsh is not installed')
    def test_zsh_completion_syntax(self):
        file=self.completion('zsh')
        syntax=subprocess.run(['zsh','-n',str(file)],text=True,capture_output=True)
        self.assertEqual(syntax.returncode,0,syntax.stderr)
        text=file.read_text()
        for word in ('#compdef cmail','setup','forward','--registrar','--dry-run','--destination','REGISTRAR'):
            self.assertIn(word,text)

    @unittest.skipUnless(shutil.which('fish'), 'fish is not installed')
    def test_fish_completion_contexts(self):
        file=self.completion('fish')
        syntax=subprocess.run(['fish','--no-config','-n',str(file)],text=True,capture_output=True)
        self.assertEqual(syntax.returncode,0,syntax.stderr)
        for words,expected in self.CONTEXTS:
            command='cmail '+' '.join(words)
            result=subprocess.run(['fish','--no-config','-c','source $argv[1]; complete -C $argv[2]',str(file),command],
                                   env=self.env,text=True,capture_output=True)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertIn(expected,[line.split('\t')[0] for line in result.stdout.splitlines()],command)

if __name__ == '__main__':
    unittest.main()
