#!/usr/bin/env python3
"""Offline checks; only synthetic accepted fixtures are sourced for Bash comparison."""
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SKILL = ROOT / "skills/cmail-setup"
SCRIPT = SKILL / "scripts/check_config.py"
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("check_config", SCRIPT)
config = importlib.util.module_from_spec(spec)
spec.loader.exec_module(config)
BIN = Path(os.environ.get("CMAIL_BIN", ROOT / "target" / "debug" / "cmail"))
# The config templates in src/config.rs (include_str!): every setting, and tokens only.
ENV_TEMPLATES = (ROOT / ".env.example", ROOT / "secrets.env.example")
# A credential-shaped run: 20+ token characters mixing letters and digits, or a well-known key prefix.
TOKEN_SHAPED = re.compile(
    r"(?<![A-Za-z0-9_\-])(?=[A-Za-z0-9_\-]*[0-9])(?=[A-Za-z0-9_\-]*[A-Za-z])[A-Za-z0-9_\-]{20,}"
    r"|\b(?:ghp_|gho_|github_pat_|glpat-|sk-|xox[abprs]-|AKIA)[A-Za-z0-9_\-]{8,}"
)


def runtime_source():
    """The Rust CLI sources the skill quotes (step names, stop strings)."""
    return "\n".join(p.read_text() for p in sorted((ROOT / "src").rglob("*.rs")))


FIXTURE = "DOMAIN=example.com\nDEST_EMAIL=user@gmail.com\nADDRESSES=hello,contact\nCLOUDFLARE_API_TOKEN='synthetic fixture only'\nGDDY_ENV=prod\n"


class ConfigTests(unittest.TestCase):
    def invoke(self, text=FIXTURE, mode=0o600):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "private.env"
            path.write_text(text)
            path.chmod(mode)
            return subprocess.run([sys.executable, str(SCRIPT), str(path)], text=True, capture_output=True)

    def test_valid_private_config(self):
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("NOT checked", result.stdout)
        self.assertNotIn("synthetic fixture", result.stdout + result.stderr)

    def test_unquoted_and_escaped_literals(self):
        config.validate(config.parse(FIXTURE.replace("'synthetic fixture only'", r"synthetic\ fixture\ only")))

    def test_missing_each_required_field(self):
        for key in ("DOMAIN", "DEST_EMAIL", "ADDRESSES", "CLOUDFLARE_API_TOKEN", "GDDY_ENV"):
            with self.subTest(key=key):
                text = "\n".join(line for line in FIXTURE.splitlines() if not line.startswith(key + "="))
                result = self.invoke(text)
                self.assertEqual(result.returncode, 1)
                self.assertIn(key, result.stderr)

    def test_expansions_and_commands_never_execute(self):
        with tempfile.TemporaryDirectory() as tmp:
            marker = Path(tmp) / "must-not-exist"
            for raw in (f"$(touch {marker})", f"`touch {marker}`", "$HOME", "x; false", "x && false", "<(false)", "~/secret"):
                with self.subTest(raw=raw):
                    result = self.invoke(FIXTURE + "GDDY_PAT=" + raw + "\n")
                    self.assertEqual(result.returncode, 1)
                    self.assertFalse(marker.exists())
                    self.assertNotIn(raw, result.stderr)

    def test_controls_cannot_hide_commands_or_comments(self):
        with tempfile.TemporaryDirectory() as tmp:
            marker = Path(tmp) / "must-not-exist"
            for separator in ("\r", "\v", "\f", "\x00", "\x1f", "\x7f", "\x85", "\u2028", "\u2029"):
                for payload in ("GDDY_PAT=x" + separator + "#;touch " + str(marker),
                                "# comment" + separator + ";touch " + str(marker)):
                    with self.subTest(separator=repr(separator), payload=payload[:12]):
                        result = self.invoke(FIXTURE + payload + "\n")
                        self.assertEqual(result.returncode, 1)
                        self.assertNotIn(str(marker), result.stdout + result.stderr)
                        self.assertFalse(marker.exists())
            self.assertEqual(self.invoke(FIXTURE.replace("\n", "\r\n")).returncode, 1)

    def test_literal_values_match_bash(self):
        import shutil
        shells = {"/bin/bash", shutil.which("bash")}
        literals = ("plain", "'literal#hash'", "literal#hash", "'literal'fragment",
                    r"literal\;fragment", r"synthetic\ fixture", '"space value"',
                    r'"keep\q"', r'"slash\\end"', r'"quote\"end"',
                    "'single'\\'quote", "'~{}*?[];|()'", "''", "'tab\tvalue'")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "synthetic.env"
            for raw in literals:
                text = FIXTURE + "GDDY_PAT=" + raw + "\n"
                expected = config.parse(text)["GDDY_PAT"]
                config.validate(config.parse(text))
                self.assertEqual(self.invoke(text).returncode, 0)
                path.write_bytes(text.encode())
                for shell in shells:
                    if not shell:
                        continue
                    with self.subTest(raw=raw, shell=shell):
                        # Fixed harness, clean environment, synthetic literals only.
                        result = subprocess.run(
                            [shell, "--noprofile", "--norc", "-c", '. "$1"; printf "%s" "$GDDY_PAT"',
                             "synthetic-config", str(path)], cwd=tmp,
                            env={"PATH": "/usr/bin:/bin", "HOME": tmp},
                            text=True, capture_output=True, timeout=3)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout, expected)

    def test_double_quote_backslashes_not_discarded(self):
        result = self.invoke(FIXTURE.replace("DOMAIN=example.com", r'DOMAIN="exam\ple.com"'))
        self.assertEqual(result.returncode, 1)
        self.assertIn("DOMAIN", result.stderr)

    def test_unsupported_shell_word_forms_fail_closed(self):
        for raw in ("x:~", "x~", "*", "{a,b}", "[ab]", "x\\", "x # comment", "x\\\nfalse"):
            with self.subTest(raw=raw):
                self.assertEqual(self.invoke(FIXTURE + "GDDY_PAT=" + raw + "\n").returncode, 1)

    def test_duplicates_and_unquoted_spaces(self):
        for text in (FIXTURE + "DOMAIN=other.example\n", FIXTURE.replace("hello,contact", "hello contact")):
            self.assertEqual(self.invoke(text).returncode, 1)

    def test_invalid_fields(self):
        for old, new in (("example.com", "https://example.com"), ("user@gmail.com", "user"),
                         ("hello,contact", "hello@example.com"), ("hello,contact", "hello,hello"),
                         ("hello,contact", "hello,"), ("prod", "unknown")):
            with self.subTest(new=new):
                self.assertEqual(self.invoke(FIXTURE.replace(old, new)).returncode, 1)

    # Local parts follow `local_valid` in src/config.rs: an RFC 5321 dot-atom of
    # at most 64 bytes from [A-Za-z0-9._+-], starting with a letter or digit.
    LOCAL_VERDICTS = (("first.last", True), ("a+b", True), ("a-b", True), ("a.+b", True), ("a._", True),
                      ("x" * 64, True), ("a.", False), ("a..b", False), ("A.b.", False), (".a", False),
                      ("_a", False), ("x" * 65, False))
    # ADDRESSES items are trimmed of spaces only, so a tab next to an item is refused.
    ADDRESS_LIST_VERDICTS = (("a, b", True), ("a ,b", True), ("a,,b", False), ("a, ,b", False),
                             ("a,b,a", False), ("a,\tb", False), ("a\t,b", False), ("first.last,a.", False))

    # SAVED_INBOXES entries follow `parse_saved` in src/config.rs.
    SAVED_VERDICTS = (("hello@example.com:me@example.net", True),
                      ("hello@example.com:me@example.net,work@example.org sales@example.org:me@example.net", True),
                      ("hello@example.com", False), ("hello@example.com:", False), (":me@example.net", False),
                      ("hello:me@example.net", False), ("hello@example.com:me@example.net,", False),
                      ("hello@example.com:me@example.net, work@example.org", False),
                      ("hello@example.com:me@example.net\twork@example.com:me@example.net", False),
                      ("hello@example.com:me@example.net  work@example.com:me@example.net", False),
                      (" hello@example.com:me@example.net", False), ("hello@example.com:me@example.net ", False),
                      ("hello@example.com:me@example.net:work@example.org", False),
                      ("hello@example.com:a..b@example.net", False),
                      ("hello@example.com:me@example.net,ME@Example.net", False),
                      ("hello@example.com:me@example.net Hello@Example.com:work@example.org", False))

    def field_cases(self):
        for local, ok in self.LOCAL_VERDICTS:
            yield "ADDRESSES", local, ok
            yield "NOTIFY_FROM", local, ok
            yield "DEST_EMAIL", local + "@gmail.com", ok
        for value, ok in self.ADDRESS_LIST_VERDICTS:
            yield "ADDRESSES", value, ok
        for value, ok in self.SAVED_VERDICTS:
            yield "SAVED_INBOXES", value, ok

    def test_local_parts_are_dot_atoms(self):
        for key, value, ok in self.field_cases():
            with self.subTest(key=key, value=value):
                if ok:
                    config.check_field(key, value)
                else:
                    with self.assertRaises(config.ConfigError):
                        config.check_field(key, value)

    @unittest.skipUnless(BIN.is_file(), "cmail binary not built (cargo build)")
    def test_local_parts_agree_with_cmail_config_check(self):
        # The binary lets the environment override the file, so drop every config key.
        env = {k: v for k, v in os.environ.items() if not k.startswith("CMAIL_") and k not in (
            "DOMAIN", "DEST_EMAIL", "ADDRESSES", "NOTIFY_FROM", "SAVED_INBOXES", "CLOUDFLARE_API_TOKEN", "CF_SENDING_TOKEN",
            "REGISTRAR", "GDDY_ENV", "GDDY_PAT", "CF_ZONE_ID", "CF_ACCOUNT_ID", "DRY_RUN", "ENV_FILE")}
        env.update(CMAIL_CF_API="http://127.0.0.1:9/client/v4", CMAIL_DOH_URL="http://127.0.0.1:9/dns-query")
        base = {line.split("=", 1)[0]: line for line in FIXTURE.splitlines()}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "config.env"
            path.write_text(FIXTURE)
            path.chmod(0o600)

            def verdicts():
                checker = subprocess.run([sys.executable, str(SCRIPT), str(path)], text=True, capture_output=True)
                binary = subprocess.run([str(BIN), "--config", str(path), "config", "check"], text=True,
                                        capture_output=True, env=env, timeout=10)
                return checker.returncode == 0, binary.returncode == 0

            self.assertEqual(verdicts(), (True, True))
            for key, value, ok in self.field_cases():
                with self.subTest(key=key, value=value):
                    lines = dict(base, **{key: f"{key}='{value}'"})
                    path.write_text("\n".join(lines.values()) + "\n")
                    self.assertEqual(verdicts(), (ok, ok))

    def test_optional_ids_and_preview(self):
        self.assertEqual(self.invoke(FIXTURE + "CF_ACCOUNT_ID=" + "a" * 32 + "\nDRY_RUN=1\n").returncode, 0)
        for field in ("CF_ACCOUNT_ID=wrong", "CF_ZONE_ID=wrong", "DRY_RUN=2"):
            self.assertEqual(self.invoke(FIXTURE + field + "\n").returncode, 1)

    def test_unknown_runtime_control_keys(self):
        for key in ("PATH", "BASH_ENV", "ENV", "UNRELATED"):
            result = self.invoke(FIXTURE + key + "=literal\n")
            self.assertEqual(result.returncode, 1)
            self.assertIn("unsupported key", result.stderr)

    def test_literal_hash_and_quoted_fragments(self):
        for raw in ("'literal#hash'", "literal#hash", "'literal'fragment", r"literal\;fragment"):
            config.validate(config.parse(FIXTURE + "GDDY_PAT=" + raw + "\n"))
        for raw in ("x # comment", "'unterminated", "x > file", "x | false", "x\x00"):
            self.assertEqual(self.invoke(FIXTURE + "GDDY_PAT=" + raw + "\n").returncode, 1)

    def test_nonregular_and_special_mode(self):
        import os
        with tempfile.TemporaryDirectory() as tmp:
            fifo = Path(tmp) / "fifo"
            os.mkfifo(fifo, 0o600)
            for path in (fifo, Path(tmp)):
                result = subprocess.run([sys.executable, str(SCRIPT), str(path)], capture_output=True, timeout=3)
                self.assertEqual(result.returncode, 1)
        self.assertEqual(self.invoke(mode=0o4600).returncode, 1)

    def test_exact_size_limit(self):
        text = FIXTURE + "#" + "a" * (65536 - len(FIXTURE.encode()) - 1)
        self.assertEqual(len(text.encode()), 65536)
        self.assertEqual(self.invoke(text).returncode, 0)
        self.assertEqual(self.invoke(text + "a").returncode, 1)

    def test_a_file_beside_domains_json_is_refused_and_unchanged(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / ".env"
            path.write_text(FIXTURE)
            path.chmod(0o600)
            commands = [[str(SCRIPT), str(path)], [str(SCRIPT), "--summary", str(path)], [str(SETTER), str(path), "REGISTRAR=godaddy"]]
            run = lambda args: subprocess.run([sys.executable, *args], text=True, capture_output=True)
            self.assertEqual([run(args).returncode for args in commands], [0, 0, 0])
            before = path.read_bytes()
            (Path(tmp) / "domains.json").write_text("{}")
            for args in commands:
                with self.subTest(args=args):
                    result = run(args)
                    self.assertEqual((result.returncode, result.stdout), (1, ""))
                    self.assertIn("use cmail config set and cmail config check instead", result.stderr)
            self.assertEqual(path.read_bytes(), before)

    def test_mode_is_not_changed(self):
        result = self.invoke(mode=0o644)
        self.assertEqual(result.returncode, 1)
        self.assertIn("mode 600", result.stderr)

    def test_symlink_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "actual"
            path.write_text(FIXTURE)
            path.chmod(0o600)
            link = Path(tmp) / "link"
            link.symlink_to(path)
            result = subprocess.run([sys.executable, str(SCRIPT), str(link)], capture_output=True)
            self.assertEqual(result.returncode, 1)

    def test_missing_path_and_usage(self):
        for args, code in (([], 2), (["/nonexistent/cmail-config"], 1)):
            result = subprocess.run([sys.executable, str(SCRIPT)] + args, text=True, capture_output=True)
            self.assertEqual(result.returncode, code)
            self.assertIn("Error:", result.stderr)
            self.assertIn("Run" if not args else "re-run", result.stderr)

    def test_malformed_secret_diagnostics_are_value_free(self):
        secret = "SYNTHETIC-DO-NOT-ECHO"
        for text in (FIXTURE + "GDDY_PAT='" + secret, FIXTURE + "bad " + secret,
                     FIXTURE + "GDDY_PAT=x;" + secret):
            result = self.invoke(text)
            self.assertEqual(result.returncode, 1)
            self.assertNotIn(secret, result.stdout + result.stderr)
            self.assertNotIn("Traceback", result.stderr)

    def test_limit_and_encoding(self):
        self.assertEqual(self.invoke(FIXTURE + "#" + "a" * 65536).returncode, 1)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "env"
            path.write_bytes(b"\xff")
            path.chmod(0o600)
            result = subprocess.run([sys.executable, str(SCRIPT), str(path)], capture_output=True)
            self.assertEqual(result.returncode, 1)
            self.assertIn(b"encoding", result.stderr)


SETTER = SKILL / "scripts/set_config.py"


def secret_keys():
    """KEYS entries that src/config.rs `is_secret` marks secret."""
    source = (ROOT / "src/config.rs").read_text()
    keys = re.search(r"pub const KEYS: \[&str; \d+\] = \[(.*?)\];", source, re.S)
    secret = re.search(r"pub fn is_secret\(key: &str\) -> bool \{\s*matches!\(key,(.*?)\)", source, re.S)
    if not keys or not secret:
        raise AssertionError("src/config.rs no longer declares KEYS / is_secret in the expected form")
    return re.findall(r'"(\w+)"', keys.group(1)), re.findall(r'"(\w+)"', secret.group(1))


def template_problems(text, secrets):
    """Why `text` is not a secret-free config template: each secret key must be assigned exactly
    once with an empty value, and no line (comments included) may carry a token-shaped value."""
    problems = []
    for key in secrets:
        values = [line.split("=", 1)[1].strip() for line in text.splitlines() if line.startswith(key + "=")]
        if len(values) != 1:
            problems.append("%s is assigned %d times, expected once" % (key, len(values)))
        elif values[0] not in ("", "''", '""'):
            problems.append("%s has a value; the template must leave it empty" % key)
    for number, line in enumerate(text.splitlines(), 1):
        if TOKEN_SHAPED.search(line):
            problems.append("line %d holds a token-shaped value" % number)
    return problems


class TemplateTests(unittest.TestCase):
    def test_env_templates_leave_every_secret_empty_and_hold_no_token(self):
        # CI keeps the shipped templates credential-free, independent of the IDD scanner's filename rule.
        keys, secrets = secret_keys()
        self.assertTrue(secrets, "is_secret lists no keys")
        self.assertLessEqual(set(secrets), set(keys))
        for template in ENV_TEMPLATES:
            with self.subTest(template=template.name):
                self.assertEqual(template_problems(template.read_text(), secrets), [])
        # The check itself must bite: a filled secret and a token-shaped comment are both caught.
        fake = "x9" * 20
        broken = "CLOUDFLARE_API_TOKEN=" + fake + "\n# pasted: " + fake + "\n"
        problems = template_problems(broken, ["CLOUDFLARE_API_TOKEN"])
        self.assertIn("CLOUDFLARE_API_TOKEN has a value; the template must leave it empty", problems)
        self.assertIn("line 2 holds a token-shaped value", problems)


class HelperTests(unittest.TestCase):
    def private(self, tmp, text, name="private.env"):
        path = Path(tmp) / name
        path.write_text(text)
        path.chmod(0o600)
        return path

    def run_script(self, *args):
        return subprocess.run([sys.executable] + [str(a) for a in args], text=True, capture_output=True)

    def test_summary_shows_public_values_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = self.private(tmp, FIXTURE + "GDDY_PAT=\n")
            result = self.run_script(SCRIPT, "--summary", path)
            self.assertEqual(result.returncode, 0, result.stderr)
            for line in ("DOMAIN=example.com", "DEST_EMAIL=user@gmail.com", "ADDRESSES=hello,contact",
                         "CLOUDFLARE_API_TOKEN set", "CF_SENDING_TOKEN absent", "GDDY_PAT empty", "CF_ZONE_ID absent",
                         "READY:"):
                self.assertIn(line, result.stdout)
            self.assertNotIn("synthetic fixture", result.stdout + result.stderr)
            partial = self.private(tmp, "DOMAIN=example.com\nCLOUDFLARE_API_TOKEN=\n", "partial.env")
            result = self.run_script(SCRIPT, "--summary", partial)
            self.assertEqual(result.returncode, 3)
            self.assertIn("NOT READY: DEST_EMAIL", result.stdout)
            self.assertIn("CLOUDFLARE_API_TOKEN empty", result.stdout)
            # A token pasted on a public line must never be echoed.
            misplaced = self.private(tmp, FIXTURE + "CF_ACCOUNT_ID=SYNTHETIC_tok_123\n", "misplaced.env")
            result = self.run_script(SCRIPT, "--summary", misplaced)
            self.assertEqual(result.returncode, 3)
            self.assertIn("CF_ACCOUNT_ID=<invalid>", result.stdout)
            self.assertNotIn("SYNTHETIC_tok_123", result.stdout + result.stderr)

    def test_summary_hides_token_like_addresses(self):
        # A misplaced credential can satisfy the permissive ADDRESSES format, so
        # --summary must show <invalid> rather than echo the token-shaped value.
        token = "testtoken" * 4  # low-entropy placeholder, 36 chars, token shape
        with tempfile.TemporaryDirectory() as tmp:
            path = self.private(tmp, FIXTURE.replace("ADDRESSES=hello,contact", f"ADDRESSES={token}"))
            result = self.run_script(SCRIPT, "--summary", path)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("ADDRESSES=<invalid>", result.stdout)
            self.assertIn("READY:", result.stdout)
            self.assertNotIn(token, result.stdout + result.stderr)
            # Ordinary short aliases are still echoed.
            normal = self.private(tmp, FIXTURE, "normal.env")
            self.assertIn("ADDRESSES=hello,contact", self.run_script(SCRIPT, "--summary", normal).stdout)

    def test_summary_checks_notify_from_and_hides_token_like_values(self):
        # NOTIFY_FROM is one local part, so a pasted token can satisfy its format too.
        token = "testtoken" * 4
        with tempfile.TemporaryDirectory() as tmp:
            for value, line in ((token, "NOTIFY_FROM=<invalid>"), ("alerts@example.com", "NOTIFY_FROM=<invalid>"),
                                ("alerts", "NOTIFY_FROM=alerts")):
                with self.subTest(value=value):
                    path = self.private(tmp, FIXTURE + "NOTIFY_FROM=" + value + "\n")
                    result = self.run_script(SCRIPT, "--summary", path)
                    self.assertIn(line, result.stdout)
                    self.assertNotIn(token, result.stdout + result.stderr)
            self.assertIn("NOTIFY_FROM absent", self.run_script(SCRIPT, "--summary", self.private(tmp, FIXTURE)).stdout)
            self.assertEqual(self.run_script(SCRIPT, self.private(tmp, FIXTURE + "NOTIFY_FROM=alerts\n")).returncode, 0)
            bad = self.run_script(SCRIPT, self.private(tmp, FIXTURE + "NOTIFY_FROM=alerts@example.com\n"))
            self.assertEqual(bad.returncode, 1)
            self.assertIn("NOTIFY_FROM:", bad.stderr)

    def test_summary_shows_saved_inboxes_and_hides_token_like_values(self):
        token = "testtoken" * 4
        saved = "hello@example.com:me@example.net,work@example.org"
        with tempfile.TemporaryDirectory() as tmp:
            for value, line in ((saved, "SAVED_INBOXES=" + saved), ("hello:me", "SAVED_INBOXES=<invalid>"),
                                ("hello@example.com:" + token + "@example.net", "SAVED_INBOXES=<invalid>")):
                with self.subTest(value=value):
                    result = self.run_script(SCRIPT, "--summary", self.private(tmp, FIXTURE + "SAVED_INBOXES=" + value + "\n"))
                    self.assertIn(line + "\n", result.stdout)
                    self.assertNotIn(token, result.stdout + result.stderr)

    def test_smart_quotes_and_non_ascii_rejected(self):
        for raw in ("\u2019abc\u2019", "caf\u00e9"):
            with tempfile.TemporaryDirectory() as tmp:
                path = self.private(tmp, FIXTURE.replace("'synthetic fixture only'", raw))
                result = self.run_script(SCRIPT, path)
                self.assertEqual(result.returncode, 1)
                self.assertIn("non-ASCII", result.stderr)
                self.assertNotIn("abc", result.stderr)

    def test_summary_keeps_file_safety_checks(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = self.private(tmp, FIXTURE)
            path.chmod(0o644)
            self.assertEqual(self.run_script(SCRIPT, "--summary", path).returncode, 1)
            path.chmod(0o600)
            path.write_text(FIXTURE + "GDDY_PAT=$(id)\n")
            result = self.run_script(SCRIPT, "--summary", path)
            self.assertEqual(result.returncode, 1)
            self.assertNotIn("synthetic fixture", result.stdout + result.stderr)

    def test_setter_updates_public_keys_and_preserves_secrets(self):
        template = (ROOT / ".env.example").read_text().replace("CLOUDFLARE_API_TOKEN=", "CLOUDFLARE_API_TOKEN='synthetic fixture only'")
        with tempfile.TemporaryDirectory() as tmp:
            path = self.private(tmp, template)
            # The template's ADDRESSES=hello default needs --replace to change.
            refused = self.run_script(SETTER, path, "ADDRESSES=hello,contact")
            self.assertEqual(refused.returncode, 1)
            self.assertIn("--replace", refused.stderr)
            self.assertEqual(self.run_script(SETTER, path, "ADDRESSES=hello", "GDDY_ENV=prod").returncode, 0)
            result = self.run_script(SETTER, "--replace", path, "DOMAIN=example.com", "DEST_EMAIL=user@gmail.com",
                                     "ADDRESSES=hello,contact", "DRY_RUN=0")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("example.com", result.stdout)
            text = path.read_text()
            self.assertIn("CLOUDFLARE_API_TOKEN='synthetic fixture only'", text)
            self.assertEqual(text.count("DOMAIN="), 1)
            self.assertEqual(oct(path.stat().st_mode & 0o777), oct(0o600))
            self.assertEqual(self.run_script(SCRIPT, path).returncode, 0)
            values = config.parse(text)
            self.assertEqual((values["DOMAIN"], values["ADDRESSES"], values["DRY_RUN"]), ("example.com", "hello,contact", "0"))
            sourced = subprocess.run(["/bin/bash", "--noprofile", "--norc", "-c",
                                      '. "$1"; printf "%s|%s" "$DOMAIN" "$ADDRESSES"', "synthetic", str(path)],
                                     env={"PATH": "/usr/bin:/bin", "HOME": tmp}, text=True, capture_output=True, timeout=3)
            self.assertEqual(sourced.stdout, "example.com|hello,contact")

    def test_setter_refuses_secrets_invalid_values_and_unsafe_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = self.private(tmp, FIXTURE)
            before = path.read_bytes()
            for arg in ("CLOUDFLARE_API_TOKEN=x", "CF_SENDING_TOKEN=x", "GDDY_PAT=x", "DOMAIN=https://x", "PATH=/tmp",
                        "ADDRESSES=a,a", "DOMAIN", "DOMAIN=example.org DOMAIN=example.net"):
                with self.subTest(arg=arg):
                    result = self.run_script(SETTER, path, *arg.split(" "))
                    self.assertEqual(result.returncode, 1)
                    self.assertIn("Nothing was written", result.stderr)
                    self.assertEqual(path.read_bytes(), before)
            self.assertEqual(self.run_script(SETTER, path).returncode, 2)
            self.assertEqual(self.run_script(SETTER, "--replace", path).returncode, 2)
            self.assertEqual(self.run_script(SETTER, path, "DOMAIN=example.org").returncode, 1)
            self.assertEqual(path.read_bytes(), before)
            unsafe = self.private(tmp, FIXTURE + "GDDY_PAT=$(id)\n", "unsafe.env")
            self.assertEqual(self.run_script(SETTER, unsafe, "DOMAIN=example.org").returncode, 1)
            link = Path(tmp) / "link"
            link.symlink_to(path)
            self.assertEqual(self.run_script(SETTER, link, "DOMAIN=example.org").returncode, 1)
            self.assertEqual(path.read_bytes(), before)
            self.assertEqual(list(Path(tmp).glob(".cmail-config.*")), [])


class SkillContractTests(unittest.TestCase):
    def test_references_resolve(self):
        body = (SKILL / "SKILL.md").read_text()
        paths = set(re.findall(r"(?:references|scripts|evals)/[\w./-]+", body))
        self.assertGreaterEqual(len(paths), 5)
        for path in paths:
            self.assertTrue((SKILL / path).is_file(), path)

    def test_nine_gates_have_check_failure_recheck(self):
        matrix = (SKILL / "references/verification.md").read_text()
        sections = re.split(r"(?m)^## Gate ", matrix)[1:]
        self.assertEqual(len(sections), 9)
        for number, section in enumerate(sections, 1):
            self.assertTrue(section.startswith(str(number) + " "))
            for field in ("Prerequisite:", "Action:", "Verify:", "Failure:", "Repair/recheck:"):
                self.assertIn(field, section)

    def test_installer_and_config_contract(self):
        body = (SKILL / "SKILL.md").read_text()
        flat = " ".join(body.replace("**", "").split())
        for text in ("brew install luongnv89/tap/cmail",
                     "curl -fsSL https://raw.githubusercontent.com/luongnv89/cmail/main/install.sh | bash",
                     "never piped unread", "verifies its SHA256", "CMAIL_BIN_DIR",
                     "cargo install --git https://github.com/luongnv89/cmail cmail", "cargo install --path .",
                     "v0.1.0 lacks", "ENV_FILE", "CMAIL_CONFIG", "${XDG_CONFIG_HOME:-~/.config}/cmail/.env",
                     "~/.config/cmail/.env", "cmail config path", "cmail --version",
                     "Run `cmail setup` as the primary path", "references/autonomous-run.md"):
            self.assertIn(text, flat)
        # The bash-era launcher model is historical only, never the current install path.
        self.assertNotIn("no `brew install cmail` exists", flat)
        for retired in ("CMAIL_DATA_DIR", "CMAIL_CONFIG_DIR", "CMAIL_REF", "bash install.sh --local"):
            self.assertNotIn(retired, body)
        self.assertIn("Do not use them for new setups", flat)
        self.assertNotIn("gate orchestrator", body)
        self.assertTrue((ROOT / "install.sh").is_file())
        self.assertIn('CMAIL_BIN_DIR', (ROOT / "install.sh").read_text())

    def test_skill_covers_both_programs_and_several_domains(self):
        # Issue #101: the skill covers both programs and multiple domains.
        body = (SKILL / "SKILL.md").read_text()
        flat = " ".join(body.split())
        for text in ("cmail-app", "cmail app", "cmail domains", "domains/<domain>.env", "--domain"):
            self.assertIn(text, flat)

    def test_dependency_and_secret_guidance(self):
        body = (SKILL / "SKILL.md").read_text()
        flat = " ".join(body.split())
        for command in ("dig -v", "gddy --version", "jq --version", "the cmail binary needs none"):
            self.assertIn(command, flat)
        # Runtime dependencies are gone; bash/curl/jq are only legacy-runtime needs.
        self.assertIn("no bash/curl/jq needed at runtime", body)
        self.assertIn("legacy bash runtimes additionally need `command -v bash`, curl and jq", flat)
        instructions = (SKILL / "references/configuration.md").read_text()
        for key in ("DOMAIN", "DEST_EMAIL", "ADDRESSES", "GDDY_ENV", "CLOUDFLARE_API_TOKEN", "GDDY_PAT"):
            self.assertIn(key, instructions)
        self.assertIn("unrecorded local editor", instructions)
        self.assertIn("not `.env`", instructions)

    def test_registrar_independent_default_and_godaddy_opt_in(self):
        body = " ".join((SKILL / "SKILL.md").read_text().split())
        description = body.split("description:", 1)[1].split("compatibility:", 1)[0]
        self.assertIn("any registrar", description)
        self.assertNotIn("other registrars", description)
        for text in ("REGISTRAR=manual", "--registrar godaddy", "only that mode can offer a purchase"):
            self.assertIn(text, body)
        run = " ".join((SKILL / "references/autonomous-run.md").read_text().split())
        self.assertIn("Registrar nameservers", run)
        self.assertIn("`Registrar nameservers`", (SKILL / "references/troubleshooting.md").read_text())
        self.assertIn('"Registrar nameservers', runtime_source())
        self.assertIn("REGISTRAR", (SKILL / "references/configuration.md").read_text())
        for value in ("manual", "godaddy"):
            config.validate(config.parse(FIXTURE + "REGISTRAR=" + value + "\n"))
        for value in ("namecheap", "GoDaddy"):
            with self.assertRaises(config.ConfigError):
                config.validate(config.parse(FIXTURE + "REGISTRAR=" + value + "\n"))

    def test_fail_closed_and_recheck_contract(self):
        body = (SKILL / "SKILL.md").read_text()
        self.assertIn("Only VERIFIED unlocks", body)
        self.assertIn("same verification check", body)
        self.assertIn("three unsuccessful repairs", body)
        self.assertIn("repeat the original check", (SKILL / "docs/README.md").read_text())

    def test_launcher_trust_precedes_help(self):
        body = (SKILL / "SKILL.md").read_text()
        trust = body.index("Before executing help")
        run = body.index("Only then use the quoted trusted absolute path")
        self.assertLess(trust, run)
        for text in ("type -t cmail", "reject aliases/functions", "provenance cannot be established",
                     "marker or familiar", "BLOCKED"):
            self.assertIn(text, body)

    def test_token_resource_proof_is_not_dashboard_login(self):
        matrix = (SKILL / "references/verification.md").read_text()
        gate = matrix.split("## Gate 4", 1)[1].split("## Gate 5", 1)[0]
        for text in ("actual configured token", "/zones/<zone-id>",
                     "/accounts/<owning-account-id>/email/routing/addresses",
                     "API success", "Dashboard login/visibility", "BLOCKED", "Read access does not prove write"):
            self.assertIn(text, gate)

    def test_context_discovery_replaces_opening_questions(self):
        body = (SKILL / "SKILL.md").read_text()
        discovery = body.index("## Discover context first")
        self.assertLess(discovery, body.index("## Select the mode"))
        self.assertLess(discovery, body.index("## Gate 1"))
        section = body[discovery:body.index("## Safety and gate contract")].replace("**", "")
        for rule in ("references/discovery.md", "never executes a found `cmail`",
                     "never reads or sources `.env`", "`unknown`", "browser access",
                     "do not ask for it", "current gate", "earliest unverified gate"):
            self.assertIn(rule, section.replace("\n", " "))
        probes = (SKILL / "references/discovery.md").read_text()
        for text in ("uname -s", "git rev-parse --show-toplevel", "command -v cmail",
                     "type -t cmail", "${XDG_CONFIG_HOME:-$HOME/.config}/cmail/.env",
                     "command -v cmail gddy jq dig brew cargo python3", "Cargo.toml", "src/main.rs",
                     "Browser access: unknown", "contents not read", "Forbidden during discovery",
                     "whence -w cmail", "Target machine", 'ls -l "$ENV_FILE"', "none in cwd",
                     "earliest unverified gate",
                     "for v in CMAIL_CONFIG ENV_FILE XDG_CONFIG_HOME CMAIL_BIN_DIR; do",
                     'printf \'%s=%s\\n\' "$v" "$(printenv "$v")"',
                     "`--config` > `CMAIL_CONFIG` > `ENV_FILE`",
                     "run the trusted binary's `cmail config path`",
                     "without creating or reading the file", "Never run it before provenance",
                     "unknown (legacy launcher; resolved after Gate 1 provenance)"):
            self.assertIn(text, probes)
        flat = " ".join(probes.split())
        # Target-machine rule: probes describe the agent shell; a mismatch stays unknown.
        self.assertIn("Probe results describe the agent's shell", flat)
        self.assertIn("A probe on a non-target shell does not answer", flat)
        self.assertIn("empty value means unset in the agent shell", flat)
        self.assertIn("confirm it at Gate 2 before selecting that config", flat)
        self.assertNotIn("printenv ENV_FILE CMAIL_BIN_DIR", probes)
        configuration = " ".join((SKILL / "references/configuration.md").read_text().split())
        self.assertIn("trusted binary's `cmail config path` prints after Gate 1 provenance", configuration)
        self.assertIn("cmail config init --config <file>", configuration)
        self.assertIn("which file their invocation actually uses", configuration)
        self.assertIn("whence -w cmail", body)
        self.assertIn("whence -w cmail", (SKILL / "references/verification.md").read_text())
        self.assertIn("target machine", section.replace("\n", " "))
        # Environment dumps could expose provider secrets during discovery.
        forbidden = flat.split("Forbidden during discovery", 1)[1].split("## ", 1)[0]
        for dump in ("`env`", "`set`", "`printenv`", "`export -p`"):
            self.assertIn(dump, forbidden)
        texts = [body] + [p.read_text() for p in sorted((SKILL / "references").glob("*.md"))]
        old_questions = re.compile(r"ask\s+os\b|terminal\s+availability|installed\s+or\s+a\s+source"
                                   r"\s+checkout|ask\s+which\s+gate\s+failed|to\s+start,\s+please\s+tell\s+me",
                                   re.IGNORECASE)
        more_questions = [re.compile(p, re.IGNORECASE) for p in (
            r"ask\s+(whether|if)\s+.*(new setup|troubleshoot)",
            r"which\s+(os|operating system)",
            r"(do you have|is there)\s+(terminal|browser)")]
        for text in texts:
            self.assertIsNone(old_questions.search(text))
            for pattern in more_questions:
                self.assertIsNone(pattern.search(text), pattern.pattern)
        recovery = (SKILL / "references/troubleshooting.md").read_text()
        self.assertIn("do not open by asking which step failed", recovery)
        link = ROOT / ".claude/skills/cmail-setup"
        self.assertTrue(link.is_symlink())
        self.assertEqual(link.resolve(), (ROOT / ".agents/skills/cmail-setup").resolve())

    def test_agent_discovery_copy_matches_source(self):
        mirror = ROOT / ".agents/skills/cmail-setup"
        source_files = sorted(p.relative_to(SKILL) for p in SKILL.rglob("*")
                              if p.is_file() and "__pycache__" not in p.parts)
        mirror_files = sorted(p.relative_to(mirror) for p in mirror.rglob("*")
                              if p.is_file() and "__pycache__" not in p.parts)
        self.assertEqual(source_files, mirror_files)
        for rel in source_files:
            self.assertEqual((SKILL / rel).read_bytes(), (mirror / rel).read_bytes(), str(rel))

    def test_autonomy_contract_and_run_protocol(self):
        body = (SKILL / "SKILL.md").read_text().replace("**", "")
        auto, stop = body.index("Auto — run without asking"), body.index("Stop — ask once")
        self.assertLess(auto, stop)
        self.assertLess(stop, body.index("## Gate 1"))
        for text in ("nameserver replacement", "domain purchase", "sudo", "Missing:", "Super important:",
                     "Wrong:", "three unsuccessful repairs", "check_config.py --summary", "set_config.py"):
            self.assertIn(text, body)
        run = " ".join((SKILL / "references/autonomous-run.md").read_text().split())
        for text in ('ENV_FILE="$cfg" "$launcher" setup </dev/null', "printf 'y\\n' |",
                     'ENV_FILE="$cfg" "$launcher" send-as </dev/null', "Receiving is set up",
                     "do not mention App Passwords or run",
                     "aborted before nameserver change", "Setup stopped at:", "paused without input",
                     "Never pipe `yes`", "Stop before pass 1", "route*.mx.cloudflare.net", "in the background",
                     "Run every pass in the background", "DRY_RUN must be absent or `0`", "DRY_RUN=0 ENV_FILE",
                     "first match wins", "needs attention", "treat the same records as approved",
                     "creating zone … in account <id>"):
            self.assertIn(text, run)
        # Pass 1 (stdin closed) must be specified before any piped approval input.
        self.assertLess(run.index("</dev/null"), run.index("printf 'y"))
        recovery = (SKILL / "references/troubleshooting.md").read_text()
        for step in ("`Dependencies`", "`Configuration`", "`GoDaddy authentication`", "`Choose domain`",
                     "`Cloudflare API token`", "`Cloudflare zone:`", "`GoDaddy: point`",
                     "`Waiting for zone activation`", "`Enable Cloudflare Email Routing`",
                     "`Destination address:`", "`Forwarding addresses`", "`cmail send-as`"):
            self.assertIn(step, recovery)
        # Recovery names each step by the prefix the binary's step header starts with. The core
        # words it (src/setup.rs), so the desktop app gives the same guidance.
        core = (ROOT / "src/setup.rs").read_text()
        for step in ("Dependencies", "Configuration", "GoDaddy authentication", "Choose domain",
                     "Cloudflare API token", "Cloudflare zone:", "GoDaddy: point",
                     "Waiting for zone activation", "Enable Cloudflare Email Routing",
                     "Destination address:", "Forwarding addresses"):
            self.assertIn('step.starts_with("%s")' % step, core)
        steps = (ROOT / "src/commands/setup.rs").read_text()
        self.assertIn("aborted before nameserver change", (ROOT / "src/godaddy.rs").read_text())
        self.assertIn("Gmail guide paused without input", steps)
        self.assertIn("Receiving is set up", steps)

    def test_sending_is_optional(self):
        source = (ROOT / "src/commands/setup.rs").read_text()
        setup = source.split("\nfn run(", 1)[1].split("\n}\n", 1)[0]
        self.assertIn("summary(&config);", setup)
        self.assertNotIn("send_as", setup)
        self.assertIn("Command::SendAs => setup::send_as(path)", (ROOT / "src/commands/mod.rs").read_text())
        body = " ".join((SKILL / "SKILL.md").read_text().split())
        self.assertIn("include it only when the user asks to send", body)
        gate9 = (SKILL / "references/verification.md").read_text().split("## Gate 9", 1)[1]
        self.assertIn("only when the user asked to send", " ".join(gate9.split()))
        for name in ("README.md", "docs/index.html", "docs/setup.html", "docs/setup.md"):
            text = " ".join((ROOT / name).read_text().split())
            self.assertIn("few simple steps", text, name)
            self.assertRegex(text, r"Sending is optional", name)
            self.assertIn("cmail send-as", text, name)

    @unittest.skipUnless(BIN.is_file(), "cmail binary not built (cargo build)")
    def test_setup_prompts_fail_closed_on_stdin(self):
        # Closed or piped stdin never answers a prompt: setup, forward and the
        # optional send-as guide refuse before any provider call or config write.
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "config.env"
            path.write_text(FIXTURE)
            path.chmod(0o600)
            env = {k: v for k, v in os.environ.items() if not k.startswith("CMAIL_") and k not in (
                "DOMAIN", "DEST_EMAIL", "ADDRESSES", "NOTIFY_FROM", "SAVED_INBOXES", "CLOUDFLARE_API_TOKEN", "CF_SENDING_TOKEN",
                "REGISTRAR", "GDDY_ENV", "GDDY_PAT", "CF_ZONE_ID", "CF_ACCOUNT_ID", "DRY_RUN", "ENV_FILE")}
            # Any provider or public DNS call would fail against a closed loopback port.
            env.update(ENV_FILE=str(path), CMAIL_CF_API="http://127.0.0.1:9/client/v4",
                       CMAIL_DOH_URL="http://127.0.0.1:9/dns-query")
            before = path.read_bytes()
            for args in (["setup"], ["forward", "hello", "--destination", "new@example.org"], ["send-as"],
                         ["forward", "hello"], ["forward", "hello", "--save", "new@example.org"],
                         ["sending", "enable"], ["sending", "enable", "--dmarc", "none"]):
                for stdin in ("", "y\n", "y\n\n"):
                    with self.subTest(args=args, stdin=stdin):
                        result = subprocess.run([str(BIN), *args], input=stdin, text=True, env=env,
                                                capture_output=True, timeout=10)
                        self.assertEqual(result.returncode, 2, result.stderr)
                        self.assertIn("requires terminal", result.stderr)
                        self.assertEqual(result.stdout, "")
            self.assertEqual(path.read_bytes(), before)

    def test_eval_floor_and_process_assertions(self):
        suite = json.loads((SKILL / "evals/evals.json").read_text())
        self.assertEqual(suite["skill_name"], "cmail-setup")
        cases = suite["evals"]
        self.assertEqual(len({item["id"] for item in cases}), len(cases))
        self.assertGreaterEqual(sum(c["kind"] == "happy-path" for c in cases), 3)
        self.assertTrue(any(c["kind"] == "edge" for c in cases))
        self.assertTrue(any(c["kind"] == "negative-trigger" for c in cases))
        for case in cases:
            self.assertTrue(case["prompt"])
            self.assertTrue(case["expected_output"])
            self.assertTrue(case["expectations"])
            if case["kind"] == "happy-path":
                self.assertTrue(any("gate" in e.lower() for e in case["expectations"]))


class Gate8ContractTests(unittest.TestCase):
    """Issue #17: prose requirements plus synthetic evidence, not a runtime API."""

    CURRENT_SUMMARY = "Receiving is set up"
    LEGACY_STOP = "Setup stopped at: Send FROM your custom address (manual, ~5 min)"
    LEGACY_PAUSE = "Gmail guide paused without input"
    ALIASES = ("hello@example.com", "contact@example.com")
    TARGET = "recipient@example.net"

    def test_documented_disjunction_keeps_exact_rules_mandatory(self):
        matrix = (SKILL / "references/verification.md").read_text()
        gate = matrix.split("## Gate 8", 1)[1].split("## Gate 9", 1)[0]
        flat = " ".join(gate.replace("**", "").split())
        completion, rules = flat.split("- In both cases,", 1)
        current, legacy = completion.split("or a trusted legacy runtime", 1)
        for requirement in ("both completion evidence and fresh exact-rule evidence",
                            "either a trusted current runtime", "`Receiving is set up` and exited 0"):
            self.assertIn(requirement, current)
        for requirement in ("offline help lacks `send-as`", self.LEGACY_STOP,
                            "and `Gmail guide paused without input` after all receiving stages",
                            "same setup pass", "pause exits nonzero"):
            self.assertIn(requirement, legacy)
        for requirement in ('ENV_FILE="$cfg" "$launcher" status --format json', "must succeed",
                            "each requested `<local>@<domain>` exactly once in `data.rules`",
                            "`enabled` true", "only value is the intended DEST_EMAIL",
                            "`rule<TAB><local>@<domain><TAB>DEST_EMAIL<TAB>enabled`",
                            "`<local>@<domain> -> DEST_EMAIL [true]`",
                            "intended DEST_EMAIL", "another target or disabled flag still fails",
                            "Unrelated aliases may exist", "incomplete", "duplicate",
                            "any failure before the checkpoint is not success",
                            "missing `send-as` alone", "current summary with nonzero exit"):
            self.assertIn(requirement, rules)
        protocol = " ".join((SKILL / "references/autonomous-run.md").read_text().split())
        self.assertIn("Exact `" + self.LEGACY_STOP + "`", protocol)
        self.assertIn("after all receiving stages in the same pass", protocol)

    def evidence(self, legacy=False):
        return dict(trusted=True, help_has_send_as=not legacy,
                    stages_complete=True, same_pass=True,
                    summary=None if legacy else self.CURRENT_SUMMARY,
                    checkpoint=self.LEGACY_STOP if legacy else None,
                    pause=self.LEGACY_PAUSE if legacy else None,
                    exit_code=1 if legacy else 0, status_exit=0,
                    rules=[(alias, self.TARGET, True) for alias in self.ALIASES])

    def accepts(self, evidence):
        # Test-only model of the conjunctive/disjunctive prose pinned above.
        # No production helper or provider execution is justified by this issue.
        current = (evidence['help_has_send_as'] is True
                   and evidence['summary'] == self.CURRENT_SUMMARY
                   and evidence['exit_code'] == 0)
        legacy = (evidence['help_has_send_as'] is False
                  and evidence['checkpoint'] == self.LEGACY_STOP
                  and evidence['pause'] == self.LEGACY_PAUSE
                  and evidence['exit_code'] != 0)
        if not (evidence['trusted'] and evidence['stages_complete']
                and evidence['same_pass'] and (current or legacy)
                and evidence['status_exit'] == 0):
            return False
        for alias in self.ALIASES:
            entries = [row for row in evidence['rules'] if row[0] == alias]
            if entries != [(alias, self.TARGET, True)]:
                return False
        return True

    def test_current_and_legacy_completion_fixtures(self):
        for legacy in (False, True):
            evidence = self.evidence(legacy)
            self.assertTrue(self.accepts(evidence))
            evidence['rules'].append(('unrelated@example.com', 'other@example.net', False))
            self.assertTrue(self.accepts(evidence))

    def test_incomplete_untrusted_or_wrong_checkpoint_fixtures_fail(self):
        for legacy in (False, True):
            changes = [dict(trusted=False), dict(stages_complete=False), dict(same_pass=False),
                       dict(status_exit=1), dict(rules=[])]
            if legacy:
                changes += [dict(help_has_send_as=True), dict(help_has_send_as=None),
                            dict(pause=None), dict(checkpoint=None), dict(exit_code=0),
                            dict(checkpoint='Setup stopped at: Forwarding addresses'),
                            dict(checkpoint='Setup stopped at: Send FROM'),
                            dict(checkpoint=self.LEGACY_STOP + ' unexpected suffix')]
            else:
                changes += [dict(exit_code=1), dict(summary=None), dict(help_has_send_as=False)]
            for change in changes:
                with self.subTest(legacy=legacy, change=change):
                    evidence = self.evidence(legacy)
                    evidence.update(change)
                    self.assertFalse(self.accepts(evidence))

    def test_missing_disabled_duplicate_wrong_target_rules_fail_in_both_paths(self):
        for legacy in (False, True):
            for alias in self.ALIASES:
                base = self.evidence(legacy)['rules']
                others = [row for row in base if row[0] != alias]
                bad_rules = [others, others + [(alias, self.TARGET, False)],
                             base + [(alias, self.TARGET, True)],
                             others + [(alias, 'wrong@example.net', True)],
                             base + [(alias, 'wrong@example.net', False)]]
                for rules in bad_rules:
                    with self.subTest(legacy=legacy, alias=alias, rules=rules):
                        evidence = self.evidence(legacy)
                        evidence['rules'] = rules
                        self.assertFalse(self.accepts(evidence))


if __name__ == "__main__":
    unittest.main(verbosity=2)
