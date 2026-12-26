#!/usr/bin/env python3
"""Open the real cmail-app window offline and check what it shows.

Runs cmail-app against the loopback Cloudflare fixture with a temporary config
and an empty HOME, so no real config, token or network is involved:
  0. --version prints the version of the repo's cmail and opens no window, also
     with no display.
  1. --screenshot: the window opens, loads, saves its own pixels and exits.
     DOMAIN, CLOUDFLARE_API_TOKEN, CMAIL_CONFIG and ENV_FILE are exported with
     other values in every run; the window must show what the config file says.
  2. The window stays open while the operating system's accessibility tree is
     read (ax_tree.swift on macOS, atspi_tree.py on Linux). macOS needs the
     Accessibility permission for the terminal and the window left on screen:
     it lists no windows for an app that is minimised or on another Space.
     Linux needs a display and a
     session bus: xvfb-run -a dbus-run-session -- python3 desktop/tests/window_check.py
     The tree must also name the window and hold the domain as a heading and the
     addresses as a table, and say which tokens the file sets, never their values.
  3. With a second domain: the tree has the domain selector with its name and
     value, which is all of them, or the domain given with --domain. With all of
     them each domain has a heading, also the one that fails to load. A screenshot
     of a screen about one domain is taken with and without one, and a domain that
     is not configured opens no window.
  4. Both again when Cloudflare refuses the request with an error that repeats
     the token: the window shows the error without it.
Options: --screenshot FILE and --tree FILE keep the results.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT / 'tests'))
from fixture_server import FixtureServer  # noqa: E402

CMAIL = Path(os.environ.get('CMAIL_BIN', ROOT / 'target' / 'debug' / 'cmail'))
APP = Path(os.environ.get('CMAIL_APP_BIN', ROOT / 'desktop' / 'target' / 'debug' / 'cmail-app'))
TOKEN = 'synthetic-token'
# Each would replace the config file's value in the CLI; the app must ignore them.
EXPORTED = {'DOMAIN': 'exported.example', 'CLOUDFLARE_API_TOKEN': 'exported-token',
            'CMAIL_CONFIG': '/nonexistent/cmail.env', 'ENV_FILE': '/nonexistent/cmail.env'}
# Only what opening a window needs; everything else, such as CMAIL_* or HOME, is dropped.
KEEP = ('PATH', 'LANG', 'DISPLAY', 'XAUTHORITY', 'WAYLAND_DISPLAY', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS')
SHOWN = ('example.com', '3 addresses, 2 enabled', 'contact@example.com',
         'pending@example.org (unverified), ghost@example.io (unregistered)', 'hello@example.com',
         'owner@example.net (verified)', 'spam@example.com', 'drop', 'enabled', 'disabled', 'catch-all', 'Reload',
         'Cloudflare token: set', 'Sending token: not set')
DUMP = ['swift', str(HERE / 'ax_tree.swift')] if sys.platform == 'darwin' else \
    ['/usr/bin/python3', str(HERE / 'atspi_tree.py')]
# Beyond the text: the window's name, the domain as a heading and the addresses as a table (#106),
# as each dumper prints a role and a name. accesskit names the macOS heading role 'Heading', not 'AXHeading'.
STRUCTURE = ("AXWindow 'cmail'", "Heading 'example.com'", "AXTable 'Addresses'", 'AXRow', 'AXCell') \
    if sys.platform == 'darwin' else \
    ("frame 'cmail'", "heading 'example.com'", "table 'Addresses'", 'table row', 'column header', 'table cell')

HEADING, TABLE = ('Heading {!r}', 'AXTable {!r}') if sys.platform == 'darwin' else ('heading {!r}', 'table {!r}')

# The domain selector, by its role, name and value.
SELECTOR = "AXPopUpButton 'Domain' {!r}" if sys.platform == 'darwin' else "combo box 'Domain' {!r}"


def fixtures():
    zone, account = 'a' * 32, 'b' * 32

    def rule(address, enabled, **action):
        return {'id': address, 'enabled': enabled, 'actions': [action],
                'matchers': [{'type': 'literal', 'field': 'to', 'value': address}]}
    return {
        '/zones?name=example.com': {'success': True, 'result': [{'id': zone, 'name': 'example.com'}]},
        f'/zones/{zone}': {'success': True, 'result': {
            'id': zone, 'name': 'example.com', 'status': 'active', 'account': {'id': account}}},
        f'/accounts/{account}/email/routing/addresses?per_page=50&page=1': {'success': True, 'result': [
            {'email': 'owner@example.net', 'verified': '2026-01-01T00:00:00Z'},
            {'email': 'pending@example.org', 'verified': None}]},
        f'/zones/{zone}/email/routing/rules?per_page=50&page=1': {'success': True, 'result': [
            rule('hello@example.com', True, type='forward', value=['owner@example.net']),
            rule('contact@example.com', False, type='forward', value=['pending@example.org', 'ghost@example.io']),
            rule('spam@example.com', True, type='drop')]},
        f'/zones/{zone}/email/routing/rules/catch_all': {'success': True, 'result': {
            'id': 'ca', 'enabled': False, 'matchers': [{'type': 'all'}], 'actions': [{'type': 'drop'}]}},
    }


def check(condition, message):
    if not condition:
        sys.exit(f'FAIL {message}')


def read_tree(command, env, expected):
    """Open the window; its accessibility tree once every expected text is in it, and what it printed."""
    with tempfile.TemporaryFile('w+') as output:
        app = subprocess.Popen(command, env=env, stdout=output, stderr=output)
        try:
            tree = wait_for(app, expected)
        finally:
            app.kill()
            app.wait()
        output.seek(0)
        return tree, output.read()


def wait_for(app, expected):
    deadline = time.monotonic() + 60
    while True:
        check(app.poll() is None, f'the window closed by itself (exit {app.returncode})')
        dump = subprocess.run([*DUMP, str(app.pid)], text=True, capture_output=True, timeout=60)
        missing = [text for text in expected if text not in dump.stdout]
        if not missing:
            return dump.stdout
        check(time.monotonic() < deadline, f'not in the accessibility tree (is the window on screen?): {missing}\n{dump.stdout}{dump.stderr}')
        time.sleep(0.5)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--screenshot', type=Path)
    parser.add_argument('--tree', type=Path)
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        config, png, calls = tmp / 'cmail.env', tmp / 'window.png', tmp / 'calls'
        config.write_text(f'DOMAIN=example.com\nCLOUDFLARE_API_TOKEN={TOKEN}\n')
        config.chmod(0o600)
        (tmp / 'responses.json').write_text(json.dumps(fixtures()))
        server = FixtureServer(str(tmp / 'responses.json'), str(calls))
        env = {key: os.environ[key] for key in KEEP if key in os.environ}
        headless = {key: value for key, value in env.items() if key not in ('DISPLAY', 'WAYLAND_DISPLAY')}
        cli_version = subprocess.run([str(CMAIL), '--version'], env=headless, text=True, capture_output=True,
                                     timeout=10).stdout
        version = subprocess.run([str(APP), '--version'], env=headless, text=True, capture_output=True, timeout=10)
        check(version.returncode == 0 and cli_version.startswith('cmail ')
              and version.stdout == 'cmail-app ' + cli_version.removeprefix('cmail '),
              f'cmail-app --version printed {version.stdout!r} (exit {version.returncode}), cmail {cli_version!r}')
        print(f'PASS {version.stdout.strip()} matches cmail --version and opens no window')

        env.update(HOME=str(tmp), CMAIL_CF_API=server.url, CMAIL_DOH_URL='http://127.0.0.1:9/dns-query', **EXPORTED)
        command = [str(APP), '--config', str(config)]

        def screenshot():
            return subprocess.run([*command, '--screenshot', str(png)], env=env, text=True, capture_output=True,
                                  timeout=60)

        shot = screenshot()
        check(shot.returncode == 0, f'--screenshot exited {shot.returncode}: {shot.stderr}')
        check(shot.stdout == '3 addresses, 2 enabled\n', f'--screenshot printed {shot.stdout!r}')
        data = png.read_bytes()
        check(data.startswith(b'\x89PNG') and len(data) > 5000, f'the screenshot is blank ({len(data)} bytes)')
        print('PASS window opened, loaded and saved itself at %dx%d pixels' % struct.unpack('>II', data[16:24]))
        print('PASS exported DOMAIN, CLOUDFLARE_API_TOKEN, CMAIL_CONFIG and ENV_FILE were ignored')
        if options.screenshot:
            shutil.copy(png, options.screenshot)

        tree, printed = read_tree(command, env, [*(repr(name) for name in SHOWN), *STRUCTURE])
        if options.tree:
            options.tree.write_text(tree)
        print(f'PASS accessibility tree names every address ({len(tree.splitlines())} elements)')
        print('PASS the window is named, the domain is a heading and the addresses are a table')
        print('PASS the tree says which tokens are set')

        check(not any('Domain' in line for line in tree.splitlines() if 'AXPopUpButton' in line or 'combo box' in line),
              'one domain needs no selector')
        other = tmp / 'domains' / 'example.org.env'
        other.parent.mkdir()
        other.write_text(f'DOMAIN=example.org\nCLOUDFLARE_API_TOKEN={TOKEN}\n')
        other.chmod(0o600)
        several_outputs = []
        # The fixture has no zone for the second domain, so its section says why, below its own heading.
        sections = [HEADING.format('example.com'), TABLE.format('Addresses of example.com'), HEADING.format('example.org')]
        alone = [HEADING.format('Could not load addresses')]
        for given, value, shown in (((), 'All domains', sections), (('--domain', 'example.org'), 'example.org', alone)):
            several, several_printed = read_tree([*command, *given], env, [SELECTOR.format(value), *shown])
            selected = subprocess.run([*command, *given, '--screenshot', str(png), '--screen', 'settings'], env=env,
                                  text=True, capture_output=True, timeout=60)
            check(selected.returncode == 0, f'--screen settings exited {selected.returncode}: {selected.stderr}')
            several_outputs += [several, several_printed, selected.stdout, selected.stderr]
        print('PASS the domain selector has a name and a value, and --domain sets it')
        print('PASS each domain has a heading, and the one given with --domain is shown by itself')
        unknown = subprocess.run([*command, '--domain', 'example.net'], env=headless, text=True, capture_output=True,
                                 timeout=10)
        check(unknown.returncode == 3 and 'example.net is not one of the configured domains' in unknown.stderr,
              f'an unknown domain exited {unknown.returncode}: {unknown.stderr!r}')
        several_outputs += [unknown.stdout, unknown.stderr]
        print('PASS a domain that is not configured opens no window')
        other.unlink()

        refused = {'_status': 403, 'success': False, 'errors': [{'code': 10000, 'message': f'denied {TOKEN}'}]}
        (tmp / 'responses.json').write_text(json.dumps({'/zones?name=example.com': refused}))
        failed = screenshot()
        check(failed.returncode == 1 and 'denied [redacted]' in failed.stderr, f'a refusal printed {failed.stderr!r}')
        failed_tree, failed_printed = read_tree(command, env, ["'Could not load addresses'", 'denied [redacted]'])
        print('PASS a refused request is shown in the window')

        everything = [*several_outputs, shot.stdout, shot.stderr, tree, printed, failed.stdout, failed.stderr, failed_tree, failed_printed]
        check(TOKEN not in ''.join(everything), 'the token leaked')
        check(EXPORTED['CLOUDFLARE_API_TOKEN'] not in ''.join(everything), 'the exported token was used')
        check(all(line.startswith('GET ') for line in calls.read_text().splitlines()), 'the window sent a write')
        server.close()
        print('PASS no token in any output, only GET requests')


if __name__ == '__main__':
    main()
