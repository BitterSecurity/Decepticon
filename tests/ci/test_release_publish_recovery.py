"""Exercise publication retry after an interrupted moving-tag promotion."""

import hashlib
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
VERSION = "1.2.3"
TAG = f"v{VERSION}"
COMMIT = "c" * 40
DIGEST = "sha256:" + "a" * 64
NAMES = (
    "decepticon-litellm",
    "decepticon-quantum-agent",
    "decepticon-cli",
    "decepticon-skillogy",
    "decepticon-sandbox",
    "decepticon-c2-sliver",
    "decepticon-rea",
    "decepticon-openshell-gateway",
)
ASSETS = (
    "checksums.txt",
    "config-checksums.txt",
    "agent-skill-checksums.txt",
    "decepticon-darwin-amd64",
    "decepticon-darwin-arm64",
    "decepticon-linux-amd64",
    "decepticon-linux-arm64",
    "decepticon-windows-amd64.exe",
    "decepticon-windows-arm64.exe",
) + tuple(f"bittersecurity-{name}_1_2_3.cyclonedx.json" for name in NAMES)


def sha(data):
    return hashlib.sha256(data).hexdigest()


MOCK = r"""#!/usr/bin/env python3
import json, os, shutil, sys
from pathlib import Path

root = Path(os.environ['MOCK_ROOT'])
name = Path(sys.argv[0]).name
args = sys.argv[1:]
state_path = root / 'state.json'
state = json.loads(state_path.read_text())
if name == 'gh':
    if args[:2] == ['api', '--paginate']:
        print(json.dumps([state['release']] + state.get('other_releases', [])))
    elif args[:2] == ['release', 'download']:
        shutil.copyfile(root / 'candidate.txt', Path(args[args.index('--dir') + 1]) / 'release-candidate.txt')
    elif args[:2] == ['release', 'edit']:
        if '--draft=false' not in args:
            sys.exit(2)
        if (root / 'fail_edit').exists():
            sys.exit(43)
        state['release']['draft'] = False
        state['release']['prerelease'] = '--prerelease=true' in args
        state_path.write_text(json.dumps(state))
        with (root / 'events').open('a') as out: out.write('publish\n')
    else:
        raise SystemExit(f'unexpected gh call: {args}')
elif name == 'docker':
    if args[:3] == ['buildx', 'imagetools', 'inspect']:
        if args[-1] != '{{json .Manifest}}':
            sys.exit(3)
        print(json.dumps({'digest': 'sha256:' + 'a' * 64}))
    elif args[:3] == ['buildx', 'imagetools', 'create']:
        count_path = root / 'create_attempts'
        count = int(count_path.read_text()) + 1 if count_path.exists() else 1
        count_path.write_text(str(count))
        failure = root / 'fail_create_at'
        if failure.exists() and count == int(failure.read_text()):
            failure.unlink()
            sys.exit(42)
        with (root / 'events').open('a') as out: out.write('promote ' + args[args.index('--tag') + 1] + '\n')
    else:
        raise SystemExit(f'unexpected docker call: {args}')
elif name == 'curl':
    url = args[-1]
    project = url.split('/')[4]
    stem = project.replace('-', '_')
    filenames = [f'{stem}-1.2.3-py3-none-any.whl', f'{stem}-1.2.3.tar.gz']
    data = {'urls': [{'filename': file, 'yanked': False, 'digests': {'sha256': 'b' * 64}} for file in filenames]}
    Path(args[args.index('--output') + 1]).write_text(json.dumps(data))
    print('200', end='')
else:
    raise SystemExit(f'unexpected tool: {name}')
"""


class ReleasePublishRecoveryTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        for name in ("gh", "docker", "curl"):
            path = bin_dir / name
            path.write_text(MOCK)
            path.chmod(0o755)
        registry = "ghcr.io/bittersecurity"
        manifest = "".join(f"{registry}/{name}:{VERSION}@{DIGEST}\n" for name in NAMES)
        asset_map = {name: "sha256:" + "d" * 64 for name in ASSETS}
        asset_map["image-digests.txt"] = "sha256:" + sha(manifest.encode())
        record = [f"tag {TAG}", f"commit {COMMIT}", "run 123"]
        record += [
            "github " + json.dumps([name, digest], separators=(",", ":"))
            for name, digest in sorted(asset_map.items())
            if name != "image-digests.txt"
        ]
        record += [f"image {DIGEST} {name}" for name in NAMES]
        for project in ("decepticon-core", "decepticon", "decepticon-sdk"):
            stem = project.replace("-", "_")
            for filename in (f"{stem}-1.2.3-py3-none-any.whl", f"{stem}-1.2.3.tar.gz"):
                record.append(f"pypi {'b' * 64} {project} {filename}")
        candidate = ("\n".join(record) + "\n").encode()
        (self.root / "candidate.txt").write_bytes(candidate)
        asset_map["release-candidate.txt"] = "sha256:" + sha(candidate)
        release = {
            "tag_name": TAG,
            "draft": True,
            "prerelease": False,
            "assets": [
                {"name": name, "state": "uploaded", "digest": digest}
                for name, digest in asset_map.items()
            ],
        }
        (self.root / "state.json").write_text(json.dumps({"release": release}))
        self.env = {
            **os.environ,
            "PATH": str(bin_dir) + os.pathsep + os.environ["PATH"],
            "MOCK_ROOT": str(self.root),
            "GITHUB_REF_NAME": TAG,
            "GITHUB_REF_TYPE": "tag",
            "GITHUB_REPOSITORY": "BitterSecurity/Decepticon",
            "GITHUB_SHA": COMMIT,
            "CANDIDATE_SHA256": sha(candidate),
        }

    def publish(self):
        return subprocess.run(
            ["bash", str(ROOT / "scripts/release-candidate.sh"), "publish"],
            cwd=ROOT,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=20,
        )

    def test_partial_registry_promotion_after_publication_is_recoverable(self):
        (self.root / "fail_create_at").write_text("3")
        first = self.publish()
        self.assertNotEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertFalse(json.loads((self.root / "state.json").read_text())["release"]["draft"])
        self.assertEqual(len((self.root / "events").read_text().splitlines()), 3)
        retried = self.publish()
        self.assertEqual(retried.returncode, 0, retried.stdout + retried.stderr)
        events = (self.root / "events").read_text().splitlines()
        self.assertEqual(events[0], "publish")
        self.assertEqual(len(events), len(NAMES) + 3)
        self.assertTrue(all(event.startswith("promote ") for event in events[1:]))
        self.assertEqual(self.publish().returncode, 0)
        self.assertEqual((self.root / "events").read_text().count("publish\n"), 1)

    def test_newer_public_final_blocks_retry(self):
        state_path = self.root / "state.json"
        state = json.loads(state_path.read_text())
        state["release"]["draft"] = False
        state["other_releases"] = [{"tag_name": "v1.2.4", "draft": False, "prerelease": False}]
        state_path.write_text(json.dumps(state))
        result = self.publish()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("newer final", result.stderr)
        self.assertFalse((self.root / "events").exists())

    def test_failed_release_publication_does_not_move_images(self):
        (self.root / "fail_edit").touch()
        result = self.publish()
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(json.loads((self.root / "state.json").read_text())["release"]["draft"])
        self.assertFalse((self.root / "events").exists())

    def test_public_release_with_wrong_classification_cannot_be_promoted(self):
        state_path = self.root / "state.json"
        state = json.loads(state_path.read_text())
        state["release"]["draft"] = False
        state["release"]["prerelease"] = True
        state_path.write_text(json.dumps(state))
        result = self.publish()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("wrong prerelease classification", result.stderr)
        self.assertFalse((self.root / "events").exists())


if __name__ == "__main__":
    unittest.main()
