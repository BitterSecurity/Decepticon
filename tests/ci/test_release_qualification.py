import hashlib
import importlib.util
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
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
        self.images.update(
            {name: "sha256:" + "a" * 64 for name, _ in identity.PROFILE_SERVICES.values()}
        )
        self.services = {
            service: {"image": f"{self.registry}/{image}:1.2.3"}
            for service, image in identity.SERVICES.items()
        }
        for service, (image, profile) in identity.PROFILE_SERVICES.items():
            self.services[service] = {
                "image": f"{self.registry}/{image}:1.2.3",
                "profiles": [profile],
            }
        self.services["langgraph"]["environment"] = {
            "DECEPTICON_PUBLIC_WEB_IMAGE": f"{self.registry}/decepticon-public-web:1.2.3"
        }
        self.services["langgraph"]["entrypoint"] = ["/bin/sh", "-ec"]
        self.services["langgraph"]["command"] = [identity.LIVE_LANGGRAPH_SCRIPT]
        self.services["time-window-resumer"]["entrypoint"] = ["decepticon-time-window-resume"]
        self.services["time-window-resumer"]["command"] = [
            "--watch",
            "--url",
            "http://langgraph:2024",
        ]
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

    def test_missing_or_mismatched_public_web_candidate_fails_closed(self):
        self.services["openshell-public-web-image"]["image"] = "decepticon-public-web:local"
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "profile image mismatch"):
            self.verify()
        self.services["openshell-public-web-image"]["image"] = (
            self.registry + "/decepticon-public-web:1.2.3"
        )
        self.services["langgraph"]["environment"]["DECEPTICON_PUBLIC_WEB_IMAGE"] = ""
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "profile image mismatch"):
            self.verify()
        self.services["langgraph"]["environment"]["DECEPTICON_PUBLIC_WEB_IMAGE"] = (
            self.registry + "/decepticon-public-web:1.2.3"
        )
        del self.images["decepticon-public-web"]
        self.write_record()
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "profile image mismatch"):
            self.verify()

    def test_new_default_project_service_requires_review(self):
        self.services["new"] = {"image": self.registry + "/decepticon-new:1.2.3"}
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "unexpected default"):
            self.verify()

    def test_langgraph_python_image_fails_closed(self):
        self.services["langgraph"]["image"] = self.registry + "/decepticon-langgraph:1.2.3"
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "image mismatch"):
            self.verify()

    def nested_eval(self, depth):
        command = "langgraph dev --host 0.0.0.0 --port 2024"
        for _ in range(depth):
            command = "eval " + shlex.quote(command)
        return command

    def test_langgraph_dev_shell_fails_closed(self):
        self.services["langgraph"]["command"] = ["langgraph dev --host 0.0.0.0 --port 2024"]
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "command mismatch for langgraph"):
            self.verify()

    def test_langgraph_dev_whitespace_and_background_fail_closed(self):
        server = "exec decepticon-quantum-server --host 0.0.0.0 --port 2024"
        for command in (
            f"langgraph  dev --host 0.0.0.0 --port 2024 &\n{server}",
            f"langgraph\tdev --host 0.0.0.0 --port 2024 &\n{server}",
            f"langgraph\ndev --host 0.0.0.0 --port 2024 &\n{server}",
            f"langgraph dev --host 0.0.0.0 --port 2024 &\n{server}",
        ):
            with self.subTest(command=command):
                self.services["langgraph"]["command"] = [command]
                self.write_rendered()
                with self.assertRaisesRegex(ValueError, "command mismatch for langgraph"):
                    self.verify()

    def test_langgraph_dev_quoted_forms_fail_closed(self):
        server = "exec decepticon-quantum-server --host 0.0.0.0 --port 2024"
        for command in (
            f"'langgraph' 'dev' --host 0.0.0.0 --port 2024 &\n{server}",
            f'"langgraph" "dev" --host 0.0.0.0 --port 2024 &\n{server}',
            f"'langgraph' \"dev\" --host 0.0.0.0 --port 2024 &\n{server}",
            f"lang\\graph dev --host 0.0.0.0 --port 2024 &\n{server}",
        ):
            with self.subTest(command=command):
                self.services["langgraph"]["command"] = [command]
                self.write_rendered()
                with self.assertRaisesRegex(ValueError, "command mismatch for langgraph"):
                    self.verify()

    def test_langgraph_dev_nested_shell_forms_fail_closed(self):
        server = "exec decepticon-quantum-server --host 0.0.0.0 --port 2024"
        for command in (
            f'langgraph "dev" --host 0.0.0.0 --port 2024 &\n{server}',
            f"\\langgraph dev --host 0.0.0.0 --port 2024 &\n{server}",
            f"langgraph \\\ndev --host 0.0.0.0 --port 2024 &\n{server}",
            f"eval 'langgraph dev --host 0.0.0.0 --port 2024' &\n{server}",
            f"sh -c 'langgraph dev --host 0.0.0.0 --port 2024' &\n{server}",
        ):
            with self.subTest(command=command):
                self.services["langgraph"]["command"] = [command]
                self.write_rendered()
                with self.assertRaisesRegex(ValueError, "command mismatch for langgraph"):
                    self.verify()

    def test_langgraph_dev_substitution_and_pipeline_fail_closed(self):
        server = "exec decepticon-quantum-server --host 0.0.0.0 --port 2024"
        for command in (
            f"`echo langgraph` dev --host 0.0.0.0 --port 2024 &\n{server}",
            f"$(echo langgraph) dev --host 0.0.0.0 --port 2024 &\n{server}",
            f"printf 'dev --host 0.0.0.0 --port 2024\\n' | xargs langgraph &\n{server}",
            f"langgraph `echo dev` --host 0.0.0.0 --port 2024 &\n{server}",
            f"echo dev --host 0.0.0.0 --port 2024 | xargs langgraph &\n{server}",
            f"langgraph${{IFS}}dev --host 0.0.0.0 --port 2024 &\n{server}",
            f"langgraph$${{IFS}}dev --host 0.0.0.0 --port 2024 &\n{server}",
            f"$$(echo langgraph) dev --host 0.0.0.0 --port 2024 &\n{server}",
            f"l=langgraph; d=dev; $l $d --host 0.0.0.0 --port 2024 &\n{server}",
            f"$$(printf '\\154anggraph') dev --host 0.0.0.0 --port 2024 &\n{server}",
            self.nested_eval(9) + f" &\n{server}",
            "echo bGFuZ2dyYXBoIGRldiAtLWhvc3QgMC4wLjAuMCAtLXBvcnQgMjAyNA== | base64 -d | sh &\n"
            + server,
            "echo '4202 trop-- 0.0.0.0 tsoh-- ved hparggnal' | rev | sh &\n" + server,
            "printf '\\154\\141\\156\\147\\147\\162\\141\\160\\150\\040\\144\\145\\166\\040\\055\\055\\150\\157\\163\\164"
            "\\040\\060\\056\\060\\056\\060\\056\\060\\040\\055\\055\\160\\157\\162\\164\\040\\062\\060\\062\\064\\012'"
            " | sh &\n" + server,
            "awk 'BEGIN{system(\"langgraph dev --host 0.0.0.0 --port 2024 &\")}'\n" + server,
            "perl -e 'system(\"langgraph dev --host 0.0.0.0 --port 2024 &\")'\n" + server,
            f"decepticon-langgraph dev --host 0.0.0.0 --port 2024 &\n{server}",
        ):
            with self.subTest(command=command):
                self.services["langgraph"]["command"] = [command]
                self.write_rendered()
                with self.assertRaisesRegex(ValueError, "command mismatch for langgraph"):
                    self.verify()

    def test_langgraph_dev_split_argv_fails_closed(self):
        self.services["langgraph"]["entrypoint"] = ["langgraph"]
        self.services["langgraph"]["command"] = ["dev", "--host", "0.0.0.0", "--port", "2024"]
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "command mismatch for langgraph"):
            self.verify()

    def test_missing_quantum_command_fails_closed(self):
        del self.services["langgraph"]["command"]
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "command mismatch for langgraph"):
            self.verify()

    def test_resumer_python_runtime_fails_closed(self):
        self.services["time-window-resumer"]["entrypoint"] = ["python", "-m", "decepticon.cli"]
        self.services["time-window-resumer"]["command"] = ["time-window-resume"]
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "command mismatch for time-window-resumer"):
            self.verify()

    def test_langgraph_python_with_server_token_fails_closed(self):
        self.services["langgraph"]["entrypoint"] = ["python"]
        self.services["langgraph"]["command"] = ["-c", "print('decepticon-quantum-server')"]
        self.write_rendered()
        with self.assertRaisesRegex(ValueError, "command mismatch for langgraph"):
            self.verify()


class CandidateRenderTest(unittest.TestCase):
    @staticmethod
    def shell_path(path):
        path = Path(path).resolve()
        value = path.as_posix()
        if os.name == "nt" and path.drive.endswith(":"):
            return "/" + value[0].lower() + value[2:]
        return value

    def shell_wrapper(self, name, command):
        path = self.bin / name
        path.write_text(
            "#!/bin/sh\nexec " + " ".join(shlex.quote(arg) for arg in command) + ' "$@"\n',
            newline="\n",
        )
        path.chmod(0o755)

    def setUp(self):
        standalone = os.environ.get("DECEPTICON_TEST_COMPOSE")
        self.bash = os.environ.get("DECEPTICON_TEST_BASH") or shutil.which("bash")
        docker = shutil.which("docker")
        if standalone:
            self.assertTrue(
                Path(standalone).is_file(), "DECEPTICON_TEST_COMPOSE must name an executable"
            )
            self.compose_command = [str(Path(standalone).resolve())]
        elif docker:
            self.compose_command = [docker, "compose"]
        else:
            self.skipTest(
                "Docker Compose CLI is unavailable; real candidate render was not exercised"
            )
        if not self.bash:
            self.skipTest("Bash is required for the real candidate render")
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.home = self.root / "home"
        self.home.mkdir()
        self.env = {"PATH": os.defpath, "HOME": self.home.as_posix()}
        if os.name == "nt":
            # Native executable loading and Compose's home lookup must use only
            # OS support plus this fixture, never the user's Docker config.
            self.env |= {
                "SYSTEMROOT": os.environ["SYSTEMROOT"],
                "USERPROFILE": str(self.home),
            }
        tools = subprocess.run(
            [
                self.bash,
                "--noprofile",
                "--norc",
                "-c",
                "PATH=/usr/bin:/bin; command -v env; command -v touch",
            ],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        self.assertEqual(tools.returncode, 0, tools.stdout + tools.stderr)
        executables = tools.stdout.splitlines()
        self.assertEqual(len(executables), 2, tools.stdout + tools.stderr)
        version = subprocess.run(
            [*self.compose_command, "version"],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if standalone:
            self.assertEqual(version.returncode, 0, version.stdout + version.stderr)
        elif version.returncode:
            self.skipTest("Docker Compose plugin is unavailable in the isolated home")
        self.work = self.root / "candidate"
        (self.work / "config").mkdir(parents=True)
        for name in ("docker-compose.yml", "config/litellm.yaml"):
            shutil.copyfile(ROOT / name, self.work / name)
        compose = (self.work / "docker-compose.yml").read_text()
        self.required = set(re.findall(r"\$\{([A-Z_][A-Z_0-9]*):\?", compose))
        # Execute only the production render step, not downloads, qualification
        # containers, or publication. Its PATH exposes no gh/curl commands.
        source = (ROOT / "scripts/maintenance/qualify-candidate.sh").read_text()
        self.step = source[source.index('touch "$work/.env"') : source.index("\nregistry=")]
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for name, executable in zip(("env", "touch"), executables, strict=True):
            self.shell_wrapper(name, [executable])
        self.invocation = self.root / "invocation.json"
        # Delegate only the exact production config argv to the real parser.
        # A standalone Compose binary takes the same argv minus "compose".
        # This is not a fake render: no daemon/start/pull/release command can run.
        guard = self.root / "compose_guard.py"
        guard.write_text(
            "import json, os, sys\n"
            "from pathlib import Path\n"
            "args = sys.argv[1:]\n"
            "if (len(args) != 10 or args[:2] != ['compose', '--project-directory']\n"
            "    or args[3] != '-f' or args[5:] != ['--profile', 'openshell', 'config', '--format', 'json']\n"
            f"    or Path(args[2]).resolve() != Path({str(self.work)!r}).resolve()\n"
            f"    or Path(args[4]).resolve() != Path({str(self.work / 'docker-compose.yml')!r}).resolve()):\n"
            "    sys.exit('Only the candidate Compose config invocation is permitted')\n"
            f"Path({str(self.invocation)!r}).write_text(json.dumps(dict(os.environ)))\n"
            "if os.name == 'nt':\n"
            "    os.environ['USERPROFILE'] = os.environ['HOME']\n"
            f"command = {self.compose_command!r} + args[1:]\n"
            "os.execv(command[0], command)\n"
        )
        self.shell_wrapper("docker", [Path(sys.executable).as_posix(), guard.as_posix()])
        self.env |= {"PATH": self.shell_path(self.bin), "GITHUB_REF_NAME": "v1.2.3-rc.1"}
        self.inputs = {
            name: (self.work / name).read_bytes()
            for name in ("docker-compose.yml", "config/litellm.yaml")
        }

    def render(self, ambient=None):
        result = subprocess.run(
            [
                self.bash,
                "--noprofile",
                "--norc",
                "-c",
                'set -euo pipefail\nwork="$1"\n' + self.step,
                "candidate-render",
                self.work.as_posix(),
            ],
            cwd=self.root,
            env=self.env | (ambient or {}),
            capture_output=True,
            text=True,
            timeout=20,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        environment = json.loads(self.invocation.read_text())
        self.assertTrue(
            self.required, "The production Compose file must require installation secrets"
        )
        for name in self.required:
            self.assertEqual(environment.get(name), "decepticon-render-only-placeholder", name)
        self.assertEqual((self.work / ".env").read_bytes(), b"")
        for name, original in self.inputs.items():
            self.assertEqual((self.work / name).read_bytes(), original, name)
        rendered = json.loads((self.work / "rendered.json").read_text())
        for service, image in identity.SERVICES.items():
            self.assertEqual(
                rendered["services"][service]["image"],
                f"ghcr.io/bittersecurity/{image}:1.2.3-rc.1",
            )
        for service, (image, profile) in identity.PROFILE_SERVICES.items():
            self.assertIn(profile, rendered["services"][service]["profiles"])
            self.assertEqual(
                rendered["services"][service]["image"],
                f"ghcr.io/bittersecurity/{image}:1.2.3-rc.1",
            )
        self.assertEqual(
            rendered["services"]["langgraph"]["environment"]["DECEPTICON_PUBLIC_WEB_IMAGE"],
            "ghcr.io/bittersecurity/decepticon-public-web:1.2.3-rc.1",
        )
        identity.require_quantum_commands(rendered["services"])
        postgres_images = [
            name
            for name, service in rendered["services"].items()
            if not service.get("profiles") and str(service.get("image", "")).startswith("postgres:")
        ]
        self.assertEqual(sorted(postgres_images), ["postgres", "quantum-db-init"])
        self.assertNotIn("quantum-postgres", rendered["services"])
        return rendered, environment

    def test_empty_onboarding_env_needs_no_real_credentials(self):
        for name in self.required:
            self.assertNotIn(name, self.env)
        self.assertFalse((self.work / ".env").exists())
        rendered, _ = self.render()
        self.assertEqual(
            rendered["services"]["litellm"]["environment"]["LITELLM_MASTER_KEY"],
            "decepticon-render-only-placeholder",
        )
        self.assertEqual(
            rendered["services"]["postgres"]["environment"]["POSTGRES_PASSWORD"],
            "decepticon-render-only-placeholder",
        )

    def test_ambient_secrets_and_compose_overrides_cannot_change_render(self):
        baseline, _ = self.render()
        ambient = {name: f"ambient-{name.lower()}" for name in self.required}
        ambient |= {
            "COMPOSE_FILE": str(self.root / "must-not-load.yml"),
            "COMPOSE_ENV_FILES": str(self.root / "must-not-load.env"),
            "COMPOSE_PROFILES": "ad",
            "COMPOSE_PROJECT_NAME": "ambient-project",
            "DECEPTICON_VERSION": "ambient-version",
            "DECEPTICON_STACK_NAME": "ambient-stack",
            "CLAUDE_CREDENTIALS_VOLUME": "/ambient/credentials.json",
            "CODEX_AUTH_VOLUME": "/ambient/auth.json",
            "GROK_AUTH_VOLUME": "/ambient/grok-auth.json",
            "GH_TOKEN": "synthetic-ambient-token",
            "OPENAI_API_KEY": "synthetic-ambient-provider-key",
            "DOCKER_HOST": "tcp://127.0.0.1:1",
        }
        rendered, environment = self.render(ambient)
        self.assertEqual(rendered, baseline)
        for name in ambient.keys() - self.required - {"DECEPTICON_VERSION"}:
            self.assertNotIn(name, environment)
        self.assertEqual(environment["DECEPTICON_VERSION"], "1.2.3-rc.1")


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
