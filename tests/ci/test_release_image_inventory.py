"""Every Compose-owned GHCR image must be built, qualified and promoted together."""

import re
import runpy
import shlex
from pathlib import Path
from unittest import TestCase, main

import yaml

ROOT = Path(__file__).resolve().parents[2]
IMAGE = re.compile(r"^ghcr\.io/bittersecurity/(decepticon-[a-z0-9-]+):")


def shell_images(script: str) -> list[str]:
    arrays = re.findall(r"\bimages=\(([^)]*)\)", script, flags=re.S)
    if len(arrays) != 1:
        raise ValueError("expected one release image array")
    return shlex.split(arrays[0])


class ReleaseImageInventoryTests(TestCase):
    def test_image_sets_cover_compose_and_each_release_stage(self) -> None:
        release = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())
        jobs = release["jobs"]
        light = [row["image"] for row in jobs["docker"]["strategy"]["matrix"]["include"]]
        heavy_rows = jobs["docker-heavy"]["strategy"]["matrix"]["include"]
        heavy = {row["image"] for row in heavy_rows}
        merge_images = jobs["docker-heavy-merge"]["strategy"]["matrix"]["image"]
        merged = set(merge_images)
        self.assertEqual(len(light), len(set(light)), "duplicate light build image")
        self.assertEqual(
            len(heavy_rows), len({(row["image"], row["platform"]) for row in heavy_rows})
        )
        self.assertEqual(len(merge_images), len(merged), "duplicate heavy manifest merge")
        self.assertSetEqual(set(light) & heavy, set(), "image built in both matrices")
        self.assertSetEqual(heavy, merged, "heavy build missing manifest merge")
        built = set(light) | heavy

        candidate = shell_images((ROOT / "scripts/release-candidate.sh").read_text())
        promote = yaml.safe_load((ROOT / ".github/workflows/promote-stable.yml").read_text())
        promote_steps = promote["jobs"]["promote-stable"]["steps"]
        step = next(
            step for step in promote_steps if step.get("name") == "Promote :<version> → :stable"
        )
        stable = shell_images(step["run"])
        self.assertEqual(len(candidate), len(set(candidate)), "duplicate candidate image")
        self.assertEqual(len(stable), len(set(stable)), "duplicate stable image")

        compose = yaml.safe_load((ROOT / "docker-compose.yml").read_text())
        configured = {
            match.group(1)
            for service in compose["services"].values()
            if (match := IMAGE.match(service.get("image", "")))
        }
        self.assertTrue(configured, "no Decepticon images found in Compose")
        default_services = {
            name: match.group(1)
            for name, service in compose["services"].items()
            if not service.get("profiles") and (match := IMAGE.match(service.get("image", "")))
        }
        qualified_services = runpy.run_path(
            str(ROOT / "scripts/maintenance/candidate_identity.py")
        )["SERVICES"]
        self.assertDictEqual(
            qualified_services,
            default_services,
            "candidate qualification omitted a default service",
        )
        for stage, images in (
            ("candidate", set(candidate)),
            ("stable", set(stable)),
            ("Compose", configured),
        ):
            with self.subTest(stage=stage):
                self.assertSetEqual(images, built, f"{stage} image inventory drifted from build")


if __name__ == "__main__":
    main()
