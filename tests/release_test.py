#!/usr/bin/env python3
"""Check the release workflow and the published crate offline (#98, #260)."""
from pathlib import Path
import re
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / '.github/workflows/release.yml'
APP_TARGETS = {
    'x86_64-unknown-linux-gnu': 'ubuntu-latest',
    'aarch64-unknown-linux-gnu': 'ubuntu-24.04-arm',
    'x86_64-apple-darwin': 'macos-latest',
    'aarch64-apple-darwin': 'macos-latest',
}


def job(text, name):
    """The lines of one top-level job, up to the next job."""
    match = re.search(r'^  ' + re.escape(name) + r':\n(.*?)(?=^  [\w-]+:\n|\Z)', text, re.M | re.S)
    if not match:
        raise AssertionError('no job ' + name)
    return match.group(1)


def targets(body):
    return dict(re.findall(r'- target: (\S+)\n\s+os: (\S+)', body))


def lock_version(name):
    lock = (ROOT / 'desktop/Cargo.lock').read_text()
    match = re.search(r'^name = "' + re.escape(name) + r'"\nversion = "([^"]+)"$', lock, re.M)
    return match and match.group(1)


class ReleaseWorkflow(unittest.TestCase):
    def setUp(self):
        self.text = WORKFLOW.read_text()

    def test_app_is_built_for_all_four_platforms(self):
        app = job(self.text, 'build-app')
        self.assertEqual(targets(app), APP_TARGETS)
        self.assertNotIn('musl', app, 'the app loads graphics libraries, which a static musl build cannot')
        self.assertIn('working-directory: desktop', app)
        self.assertIn('cargo build --release --locked --target ${{ matrix.target }}', app)
        self.assertIn('rustup toolchain install stable', app)

    def test_app_archive_is_named_per_platform_and_smoke_tested(self):
        app = job(self.text, 'build-app')
        self.assertIn('tar -czf cmail-app-${{ matrix.target }}.tar.gz -C "$stage" cmail-app LICENSE README.md', app)
        self.assertIn('path: cmail-app-${{ matrix.target }}.tar.gz', app)
        self.assertIn('if-no-files-found: error', app)
        self.assertIn('desktop/target/${{ matrix.target }}/release/cmail-app --version', app)
        self.assertIn('[ "$out" = "cmail-app ${TAG#v}" ]', app)

    def test_cli_build_is_unchanged(self):
        self.assertEqual(targets(job(self.text, 'build')), {
            'x86_64-unknown-linux-musl': 'ubuntu-latest',
            'aarch64-unknown-linux-musl': 'ubuntu-24.04-arm',
            'x86_64-apple-darwin': 'macos-latest',
            'aarch64-apple-darwin': 'macos-latest',
        })

    def test_a_failure_in_either_program_blocks_the_release(self):
        publish = job(self.text, 'publish')
        self.assertRegex(publish, r'(?m)^    needs: \[build, build-app\]$')
        # Both programs' archives are named cmail-*, so SHA256SUMS lists them all.
        self.assertIn('sha256sum cmail-*.tar.gz > SHA256SUMS', publish)
        self.assertIn('merge-multiple: true', publish)

    def test_actions_stay_pinned(self):
        uses = re.findall(r'uses: (\S+)', self.text)
        self.assertEqual(len(uses), 5)
        for action in uses:
            self.assertRegex(action, r'^actions/[\w-]+@[a-f0-9]{40}$')

    def test_app_lock_file_matches_the_crate_version(self):
        # build-app runs cargo --locked, so a version bump without a desktop/Cargo.lock update
        # would stop the release; catch it before the tag.
        version = re.search(r'^version = "([^"]+)"$', (ROOT / 'Cargo.toml').read_text(), re.M).group(1)
        self.assertEqual(lock_version('cmail'), version,
                         'run: cd desktop && cargo update -p cmail --offline')
        self.assertIn('desktop/Cargo.lock', job(self.text, 'build-app'))


class PublishedCrate(unittest.TestCase):
    def test_the_crate_contains_both_templates(self):
        # src/config.rs includes both files, so the crate does not build without them.
        result = subprocess.run(['cargo', 'package', '--list', '--allow-dirty', '--locked', '--offline'],
                                cwd=ROOT, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        files = result.stdout.splitlines()
        self.assertIn('.env.example', files)
        self.assertIn('secrets.env.example', files)
        # The skill has a LICENSE and a README.md too: only those of the crate itself belong in it.
        self.assertEqual([f for f in files if '/' in f and not f.startswith('src/')], [])


if __name__ == '__main__':
    unittest.main(verbosity=2)
