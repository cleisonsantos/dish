"""Offline checks for the `curl | sh` bootstrap installer; uses a local file:// release."""
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/install.sh"
DOCS_SCRIPT = ROOT / "docs/install.sh"
UPDATE_RS = ROOT / "src/update.rs"
FIXTURES = ROOT / "tests/fixtures/update"
TEST_PRIVATE_KEY = FIXTURES / "test-private.pem"
TEST_PUBLIC_KEY = (FIXTURES / "test.pub").read_text(encoding="utf-8").strip()
INSTALL_KEY_PATTERN = re.compile(r"^install_public_key=(\S+)$", re.MULTILINE)
UPDATE_KEY_PATTERN = re.compile(r'pub const UPDATE_PUBLIC_KEY: &str = "([^"]+)";')
TAG = "v0.1.0-test.1"
VERSION = TAG[1:]
ASSET = f"dish-{VERSION}-linux-x86_64.tar.gz"
ORIGINAL_BINARY = b"#!/bin/sh\necho fake dish\n"


def openssl(*args, input_bytes=None):
    return subprocess.run(
        ["openssl", *args],
        input=input_bytes,
        capture_output=True,
        check=True,
    )


@unittest.skipUnless(
    all(shutil.which(name) for name in (
        "curl", "tar", "sha256sum", "bash", "python3", "openssl")),
    "bootstrap installer tools are not available",
)
class InstallScriptTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="dish-install-")
        self.addCleanup(self.temporary.cleanup)
        self.directory = Path(self.temporary.name)
        self.server = self.directory / "server" / TAG
        self.server.mkdir(parents=True)
        self.archive = self.server / ASSET
        self.build_archive()
        self.publish_manifest()
        self.write_checksum()
        self.home = self.directory / "home"
        self.home.mkdir()
        self.fakebin = self.directory / "fakebin"
        self.fakebin.mkdir()
        self.env = os.environ.copy()
        self.env.pop("XDG_DATA_HOME", None)
        self.env.pop("DISH_INSTALL_API_URL", None)
        self.env["HOME"] = str(self.home)
        self.env["DISH_INSTALL_BASE_URL"] = self.server.parent.as_uri()
        self.env["PATH"] = str(self.fakebin) + os.pathsep + self.env["PATH"]
        # The production script never accepts another key; the test copy below
        # swaps only the embedded constant for the public test key.
        self.script = self.directory / "install.sh"
        self.script.write_text(self.script_with_test_key(), encoding="utf-8")

    def script_with_test_key(self):
        text = SCRIPT.read_text(encoding="utf-8")
        match = INSTALL_KEY_PATTERN.search(text)
        if match is None:
            raise AssertionError("install_public_key declaration not found")
        old = f"install_public_key={match.group(1)}"
        new = f"install_public_key={TEST_PUBLIC_KEY}"
        return text.replace(old, new, 1)

    def build_archive(self, binary=ORIGINAL_BINARY, install_script=None):
        top = f"dish-{VERSION}-linux-x86_64"
        entries = {
            f"{top}/bin/dish": (binary, 0o755),
            f"{top}/share/icons/dish.png": (b"fake icon bytes\n", 0o644),
            f"{top}/share/licenses/LICENSE.txt": (b"fake license\n", 0o644),
            f"{top}/install.sh": (
                install_script or (ROOT / "scripts/install-release.sh").read_bytes(),
                0o755,
            ),
            f"{top}/uninstall.sh": (
                (ROOT / "scripts/uninstall-release.sh").read_bytes(), 0o755),
            f"{top}/BUILD.json": (b"{}\n", 0o644),
        }
        with tarfile.open(self.archive, "w:gz") as archive:
            for name, (data, mode) in entries.items():
                info = tarfile.TarInfo(name)
                info.size = len(data)
                info.mode = mode
                info.mtime = 0
                archive.addfile(info, io.BytesIO(data))

    def manifest_document(self, sha256, tag=TAG, version=VERSION, name=ASSET):
        return {
            "schema": 1,
            "version": version,
            "tag": tag,
            "channel": "prerelease",
            "published_at": "2026-10-26T12:00:00Z",
            "notes_url": f"https://github.com/cleisonsantos/dish/releases/tag/{tag}",
            "target": "x86_64-unknown-linux-gnu",
            "minimum_glibc": "2.39",
            "assets": [
                {
                    "kind": "portable-linux-x86_64",
                    "name": name,
                    "size": self.archive.stat().st_size,
                    "sha256": sha256,
                    "url": f"https://github.com/cleisonsantos/dish/releases/download/{tag}/{name}",
                }
            ],
        }

    def write_signature(self, data):
        # Same minisign layout the release tooling produces. The script checks
        # the ED packet (algorithm, key id and signature) but not the trusted
        # comment's global signature, so the fourth line is opaque test data.
        key_id = base64.b64decode(TEST_PUBLIC_KEY, validate=True)[2:10]
        digest = openssl("dgst", "-blake2b512", "-binary", input_bytes=data).stdout
        sig_path = self.directory / "signature.bin"
        digest_path = self.directory / "digest.bin"
        digest_path.write_bytes(digest)
        openssl(
            "pkeyutl", "-sign", "-rawin",
            "-inkey", str(TEST_PRIVATE_KEY),
            "-in", str(digest_path),
            "-out", str(sig_path),
        )
        signature = sig_path.read_bytes()
        if len(signature) != 64:
            raise AssertionError("Ed25519 signature must be 64 bytes")
        packet = b"ED" + key_id + signature
        content = (
            "untrusted comment: test fixture only\n"
            f"{base64.b64encode(packet).decode()}\n"
            "trusted comment: test fixture only\n"
            f"{base64.b64encode(b'opaque global signature'.ljust(64, b'\0')).decode()}\n"
        )
        (self.server / "latest.json.minisig").write_text(content, encoding="utf-8")

    def publish_manifest(self, sha256=None, sign=True, **kwargs):
        digest = sha256 or hashlib.sha256(self.archive.read_bytes()).hexdigest()
        data = (json.dumps(self.manifest_document(digest, **kwargs), indent=2) + "\n").encode()
        (self.server / "latest.json").write_bytes(data)
        if sign:
            self.write_signature(data)
        else:
            (self.server / "latest.json.minisig").unlink(missing_ok=True)

    def republish_archive(self, binary=ORIGINAL_BINARY, install_script=None):
        self.build_archive(binary=binary, install_script=install_script)
        self.publish_manifest()
        self.write_checksum()

    def write_checksum(self, digest=None, name=None):
        digest = digest or hashlib.sha256(self.archive.read_bytes()).hexdigest()
        name = name or self.archive.name
        self.archive.with_name(self.archive.name + ".sha256").write_text(
            f"{digest}  {name}\n")

    def run_installer(self, *args, stdin_script=False):
        if stdin_script:
            return subprocess.run(
                ["sh", "-s", "--", *args],
                input=self.script_with_test_key(),
                capture_output=True,
                text=True,
                timeout=60,
                env=self.env,
                start_new_session=True,
            )
        return subprocess.run(
            ["sh", str(self.script), *args],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=60,
            env=self.env,
            start_new_session=True,
        )

    def installed_bin(self, root=None):
        return (root or self.home) / ".local/bin/dish"

    def desktop_entry(self, root=None):
        return (root or self.home) / ".local/share/applications/dish.desktop"

    def assert_nothing_installed(self):
        self.assertFalse((self.home / ".local").exists())

    def test_installs_requested_version(self):
        result = self.run_installer("--version", TAG, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        binary = self.installed_bin()
        self.assertTrue(binary.is_file())
        self.assertTrue(os.access(binary, os.X_OK))
        self.assertTrue(self.desktop_entry().is_file())
        self.assertTrue((self.home / ".local/share/dish/licenses/LICENSE.txt").is_file())

    def test_accepts_version_without_v(self):
        result = self.run_installer("--version", VERSION, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_bin().is_file())

    def test_piped_script(self):
        result = self.run_installer("--version", TAG, "--yes", stdin_script=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_bin().is_file())

    def test_resolves_latest_from_api(self):
        releases = self.directory / "releases.json"
        releases.write_text(json.dumps([
            {"tag_name": TAG},
            {"tag_name": "v0.0.9"},
        ], indent=2) + "\n")
        self.env["DISH_INSTALL_API_URL"] = releases.as_uri()
        result = self.run_installer("--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_bin().is_file())

    def test_wrong_checksum_aborts_without_installing(self):
        self.write_checksum(digest="0" * 64)
        result = self.run_installer("--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("manifesto assinado", result.stderr)
        self.assert_nothing_installed()

    def test_manifest_sha_disagrees_with_release_checksum(self):
        self.write_checksum(digest="f" * 64)
        result = self.run_installer("--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("diverge do hash do manifesto assinado", result.stderr)
        self.assert_nothing_installed()

    def test_tampered_archive_aborts(self):
        with self.archive.open("ab") as handle:
            handle.write(b"tampered")
        result = self.run_installer("--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Checksum", result.stderr)
        self.assert_nothing_installed()

    def test_modified_manifest_after_signing_aborts(self):
        manifest = self.server / "latest.json"
        manifest.write_bytes(manifest.read_bytes() + b" ")
        result = self.run_installer("--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Assinatura do manifesto", result.stderr)
        self.assert_nothing_installed()

    def test_missing_signed_manifest_aborts(self):
        (self.server / "latest.json").unlink()
        (self.server / "latest.json.minisig").unlink()
        result = self.run_installer("--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("manifesto assinado", result.stderr)
        self.assertIn(".tar.gz", result.stderr)
        self.assert_nothing_installed()

    def test_missing_release_fails(self):
        result = self.run_installer("--version", "v9.9.9", "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assert_nothing_installed()

    def test_update_replaces_binary_and_keeps_desktop(self):
        result = self.run_installer("--version", TAG, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.installed_bin().read_bytes(), ORIGINAL_BINARY)
        self.assertTrue(self.desktop_entry().is_file())

        updated = b"#!/bin/sh\necho fake dish updated\n"
        self.republish_archive(binary=updated)
        result = self.run_installer("--update", "--version", TAG, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.installed_bin().read_bytes(), updated)
        self.assertTrue(os.access(self.installed_bin(), os.X_OK))
        self.assertTrue(self.desktop_entry().is_file())
        self.assertIn("atualizado", result.stdout)

    def test_update_failure_restores_previous_installation(self):
        result = self.run_installer("--version", TAG, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        previous = self.installed_bin().read_bytes()

        failing_installer = (
            b"#!/bin/sh\n"
            b"printf 'broken\\n' > \"${HOME:?}/.local/bin/dish\"\n"
            b"exit 1\n"
        )
        self.republish_archive(install_script=failing_installer)
        result = self.run_installer("--update", "--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.installed_bin().read_bytes(), previous)
        self.assertTrue(os.access(self.installed_bin(), os.X_OK))
        self.assertTrue(self.desktop_entry().is_file())
        self.assertIn("Nada foi alterado", result.stderr)

    def test_update_with_invalid_signature_leaves_installation_untouched(self):
        result = self.run_installer("--version", TAG, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        previous = self.installed_bin().read_bytes()

        manifest = self.server / "latest.json"
        manifest.write_bytes(manifest.read_bytes() + b" ")
        result = self.run_installer("--update", "--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Assinatura do manifesto", result.stderr)
        self.assertEqual(self.installed_bin().read_bytes(), previous)
        self.assertTrue(self.desktop_entry().is_file())

    def test_update_without_installation_fails(self):
        result = self.run_installer("--update", "--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("instalação existente", result.stderr)
        self.assert_nothing_installed()

    def test_update_without_version_resolves_latest(self):
        result = self.run_installer("--version", TAG, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)

        updated = b"#!/bin/sh\necho fake dish updated\n"
        self.republish_archive(binary=updated)
        releases = self.directory / "releases.json"
        releases.write_text(json.dumps([{"tag_name": TAG}]) + "\n")
        self.env["DISH_INSTALL_API_URL"] = releases.as_uri()
        result = self.run_installer("--update", "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.installed_bin().read_bytes(), updated)

    def test_update_failure_without_binary_restores_previous(self):
        result = self.run_installer("--version", TAG, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        previous = self.installed_bin().read_bytes()

        removing_installer = (
            b"#!/bin/sh\n"
            b"rm -f \"${HOME:?}/.local/bin/dish\"\n"
            b"exit 0\n"
        )
        self.republish_archive(install_script=removing_installer)
        result = self.run_installer("--update", "--version", TAG, "--yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.installed_bin().read_bytes(), previous)
        self.assertIn("Nada foi alterado", result.stderr)

    def test_update_and_uninstall_conflict(self):
        result = self.run_installer("--update", "--uninstall", "--yes")
        self.assertEqual(result.returncode, 2, result.stderr)
        result = self.run_installer("--uninstall", "--update", "--yes")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assert_nothing_installed()

    def test_verify_manifest_accepts_real_minisign_fixture(self):
        result = self.run_installer(
            "--verify-manifest",
            str(FIXTURES / "0.1.0.json"),
            str(FIXTURES / "0.1.0.json.minisig"),
        )
        self.assertEqual(result.returncode, 0, result.stderr)

        tampered = self.directory / "tampered.json"
        tampered.write_bytes((FIXTURES / "0.1.0.json").read_bytes() + b" ")
        result = self.run_installer(
            "--verify-manifest",
            str(tampered),
            str(FIXTURES / "0.1.0.json.minisig"),
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Assinatura do manifesto", result.stderr)

    def test_docs_install_script_is_identical(self):
        self.assertTrue(
            DOCS_SCRIPT.is_file(),
            "docs/install.sh não existe; copie scripts/install.sh para docs/install.sh",
        )
        self.assertEqual(
            DOCS_SCRIPT.read_bytes(),
            SCRIPT.read_bytes(),
            "docs/install.sh diverge de scripts/install.sh; "
            "copie scripts/install.sh para docs/install.sh",
        )

    def test_embedded_key_matches_update_public_key(self):
        match = INSTALL_KEY_PATTERN.search(SCRIPT.read_text(encoding="utf-8"))
        self.assertIsNotNone(match, "install_public_key declaration not found")
        update = UPDATE_KEY_PATTERN.search(UPDATE_RS.read_text(encoding="utf-8"))
        self.assertIsNotNone(update, "UPDATE_PUBLIC_KEY declaration not found")
        self.assertEqual(match.group(1), update.group(1))
        self.assertNotEqual(match.group(1), TEST_PUBLIC_KEY,
                            "the production script cannot embed the test key")

    def fake_uname(self, system, machine):
        path = self.fakebin / "uname"
        path.write_text(
            "#!/bin/sh\n"
            "case \"$1\" in\n"
            f"  -s) echo {system} ;;\n"
            f"  -m) echo {machine} ;;\n"
            f"  *) echo {system} ;;\n"
            "esac\n")
        path.chmod(0o755)

    def test_unsupported_platform(self):
        for system, machine in [("Linux", "aarch64"), ("Darwin", "x86_64")]:
            with self.subTest(system=system, machine=machine):
                self.fake_uname(system, machine)
                result = self.run_installer("--version", TAG, "--yes")
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("x86_64", result.stderr)
                self.assert_nothing_installed()

    def test_refuses_root(self):
        path = self.fakebin / "id"
        path.write_text("#!/bin/sh\necho 0\n")
        path.chmod(0o755)
        result = self.run_installer("--version", TAG, "--yes")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("usuário", result.stderr)
        self.assert_nothing_installed()

    def test_prefix(self):
        prefix = self.directory / "custom"
        result = self.run_installer("--version", TAG, "--prefix", str(prefix), "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_bin(prefix).is_file())
        self.assert_nothing_installed()

        result = self.run_installer("--version", TAG, "--prefix", "relative", "--yes")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assert_nothing_installed()

    def test_uninstall(self):
        result = self.run_installer("--version", TAG, "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_bin().is_file())

        result = self.run_installer("--version", TAG, "--uninstall", "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.installed_bin().exists())
        self.assertFalse(self.desktop_entry().exists())
        self.assertFalse(
            (self.home / ".local/share/icons/hicolor/512x512/apps/dish.png").exists())
        self.assertFalse((self.home / ".local/share/dish/licenses").exists())

        prefix = self.directory / "custom"
        result = self.run_installer("--version", TAG, "--prefix", str(prefix), "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_bin(prefix).is_file())
        result = self.run_installer("--version", TAG, "--prefix", str(prefix), "--uninstall", "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.installed_bin(prefix).exists())

    def test_no_desktop(self):
        result = self.run_installer("--version", TAG, "--no-desktop", "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_bin().is_file())
        desktop = self.desktop_entry()
        self.assertFalse(desktop.exists())

        desktop.parent.mkdir(parents=True, exist_ok=True)
        desktop.write_text("[Desktop Entry]\nName=Existing\n")
        result = self.run_installer("--version", TAG, "--no-desktop", "--yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.installed_bin().is_file())
        self.assertTrue(desktop.exists())

    def test_invalid_version_rejected(self):
        result = self.run_installer("--version", "v1;rm", "--yes")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assert_nothing_installed()

    def test_help(self):
        result = self.run_installer("--help")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--prefix", result.stdout)
        self.assertIn("--update", result.stdout)

    def test_unknown_option(self):
        result = self.run_installer("--bogus")
        self.assertEqual(result.returncode, 2, result.stderr)

    def test_syntax(self):
        shells = ["bash"]
        if shutil.which("dash"):
            shells.append("dash")
        for shell in shells:
            with self.subTest(shell=shell):
                result = subprocess.run(
                    [shell, "-n", str(SCRIPT)], capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
