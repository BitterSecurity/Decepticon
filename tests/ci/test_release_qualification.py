import hashlib
import importlib.util
import json
import tempfile
import unittest
import urllib.request
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/maintenance" / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


identity = load("candidate_identity")
public = load("check_public_installers")
proxy = load("qualify_proxy")


def digest(data):
    return hashlib.sha256(data).hexdigest()


class CandidateIdentityTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        (self.root / "config").mkdir()
        for name in identity.FILES:
            (self.root / name).write_bytes(name.encode())
        manifest = "".join(f"{digest(name.encode())}  {name}\n" for name in identity.FILES)
        (self.root / "config-checksums.txt").write_text(manifest)
        self.record = self.root / "candidate.txt"
        self.rendered = self.root / "rendered.json"
        self.registry = "ghcr.io/bittersecurity"
        self.images = {name: "sha256:" + "a" * 64 for name in identity.SERVICES.values()}
        self.services = {
            service: {"image": f"{self.registry}/{image}:1.2.3"}
            for service, image in identity.SERVICES.items()
        }
        self.write_record()
        self.write_rendered()

    def write_record(self):
        manifest = (self.root / "config-checksums.txt").read_bytes()
        lines = [
            "tag v1.2.3",
            "github " + json.dumps(["config-checksums.txt", "sha256:" + digest(manifest)]),
        ]
        lines += [f"image {value} {name}" for name, value in self.images.items()]
        self.record.write_text("\n".join(lines) + "\n")

    def write_rendered(self):
        self.rendered.write_text(json.dumps({"services": self.services}))

    def verify(self):
        identity.verify(self.root, self.record, self.rendered, "v1.2.3", self.registry)

    def test_valid_and_optional_service(self):
        self.services["optional"] = {"image": "unrelated:latest", "profiles": ["extra"]}
        self.write_rendered()
        self.verify()

    def test_modified_download(self):
        (self.root / "config/litellm.yaml").write_text("different")
        with self.assertRaisesRegex(ValueError, "checksum mismatch"):
            self.verify()

    def test_modified_manifest(self):
        (self.root / "config-checksums.txt").write_text("different")
        with self.assertRaisesRegex(ValueError, "manifest digest"):
            self.verify()

    def test_wrong_image_tag_or_digest_inventory(self):
        self.services["litellm"]["image"] = self.registry + "/decepticon-litellm:latest"
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "image mismatch"):
            self.verify()
        self.services["litellm"]["image"] = self.registry + "/decepticon-litellm:1.2.3"
        self.write_rendered()
        del self.images["decepticon-litellm"]
        self.write_record()
        with self.assertRaisesRegex(ValueError, "image mismatch"):
            self.verify()

    def test_new_default_project_service_requires_review(self):
        self.services["new"] = {"image": self.registry + "/decepticon-new:1.2.3"}
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "unexpected default"):
            self.verify()


class ProxyQualificationTest(unittest.TestCase):
    def test_rejects_mutable_or_malformed_image_references(self):
        checksum = "a" * 64
        for value in (
            "decepticon-litellm:qualification",
            "ghcr.io/bittersecurity/decepticon-litellm:latest",
            "ghcr.io/bittersecurity/another-image@sha256:" + checksum,
            "sha256:" + checksum[:-1],
        ):
            with self.subTest(image=value):
                self.assertFalse(proxy.immutable_image(value))

    def test_accepts_local_and_registry_immutable_identities(self):
        checksum = "a" * 64
        self.assertTrue(proxy.immutable_image("sha256:" + checksum))
        self.assertTrue(
            proxy.immutable_image("ghcr.io/bittersecurity/decepticon-litellm@sha256:" + checksum)
        )


class PublicIntegrityTest(unittest.TestCase):
    def setUp(self):
        self.data = {
            public.LATEST: json.dumps(
                {"tag_name": "v1.2.3", "draft": False, "prerelease": False}
            ).encode(),
            public.URLS["shell"]: b"shell",
            public.URLS["powershell"]: b"powershell",
        }
        self.pins = {"shell": digest(b"shell"), "powershell": digest(b"powershell")}

    def check(self):
        public.check("v1.2.3", self.pins, self.data.__getitem__)

    def test_valid(self):
        self.check()

    def test_mismatched_script(self):
        self.data[public.URLS["powershell"]] = b"different"
        with self.assertRaisesRegex(ValueError, "powershell installer"):
            self.check()

    def test_metadata_token_never_goes_to_installer_or_redirect(self):
        fixture_token = "synthetic-metadata-token"
        with (
            patch.dict(public.os.environ, {"GH_TOKEN": fixture_token}),
            patch.object(public.urllib.request, "urlopen") as open_url,
        ):
            response = open_url.return_value.__enter__.return_value
            response.geturl.return_value = public.LATEST
            response.read.return_value = b"{}"
            public.fetch(public.LATEST)
            request = open_url.call_args.args[0]
            self.assertEqual(request.get_header("Authorization"), f"Bearer {fixture_token}")
            redirected = urllib.request.HTTPRedirectHandler().redirect_request(
                request, None, 302, "", {}, public.URLS["shell"]
            )
            self.assertIsNone(redirected.get_header("Authorization"))
            for url in public.URLS.values():
                response.geturl.return_value = url
                public.fetch(url)
                self.assertIsNone(open_url.call_args.args[0].get_header("Authorization"))

    def test_mismatched_release(self):
        self.data[public.LATEST] = json.dumps(
            {"tag_name": "v1.2.4", "draft": False, "prerelease": False}
        ).encode()
        with self.assertRaisesRegex(ValueError, "latest final"):
            self.check()

    def test_missing_pin(self):
        self.pins["shell"] = ""
        with self.assertRaisesRegex(ValueError, "pins required"):
            self.check()


if __name__ == "__main__":
    unittest.main()
