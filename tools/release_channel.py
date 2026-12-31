#!/usr/bin/env python3
"""Publish an immutable library source release from its qualified channel branch."""
import json
import hashlib
from pathlib import Path
import os
import re
import subprocess
import sys

CHANNELS = {"stable", "testing", "unstable"}


def release_identity(event, ref, version):
    branch = ref.removeprefix("refs/heads/")
    if event != "push" or not ref.startswith("refs/heads/") or branch not in CHANNELS:
        raise ValueError("Release requires a push to stable, testing or unstable")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?", version):
        raise ValueError(f"Invalid declared release version: {version}")
    core, plus, metadata = version.partition("+")
    tag = "v" + core + ("" if branch == "stable" else "-" + branch) + plus + metadata
    return branch, tag


def build_identity(event, ref, run):
    branch = ref.removeprefix("refs/heads/")
    if event != "push" or not ref.startswith("refs/heads/") or branch not in CHANNELS:
        raise ValueError("Release requires a push to stable, testing or unstable")
    if not re.fullmatch(r"[1-9][0-9]*", run):
        raise ValueError("Invalid build number")
    return branch, f"build-{run}" + ("" if branch == "stable" else "-" + branch)


def gh(*args, absent=False):
    result = subprocess.run(["gh", *args], text=True, capture_output=True, check=False)
    if result.returncode:
        if absent and "HTTP 404" in result.stderr:
            return None
        raise RuntimeError(result.stderr.strip() or "GitHub CLI failed")
    return result.stdout.strip()


def publish(repo, sha, branch, tag, invoke=gh, assets=()):
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        raise ValueError("Invalid repository")
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("Invalid source SHA")
    prerelease = branch != "stable"
    ref = f"repos/{repo}/git/ref/tags/{tag}"
    # Only a confirmed 404 permits creating an immutable new tag.
    if invoke("api", ref, absent=True) is None:
        invoke("api", "-X", "POST", f"repos/{repo}/git/refs", "-f", f"ref=refs/tags/{tag}", "-f", f"sha={sha}")
    # Resolve lightweight and annotated tags to their commit; reject any collision.
    resolved = invoke("api", f"repos/{repo}/commits/{tag}", "--jq", ".sha")
    if resolved != sha:
        raise RuntimeError(f"Immutable tag {tag} points to {resolved}, not qualified source {sha}")
    endpoint = f"repos/{repo}/releases/tags/{tag}"
    existing = invoke("api", endpoint, absent=True)
    if existing is None:
        args = ["release", "create", tag, *assets, "--repo", repo, "--verify-tag",
                "--title", tag, "--notes", f"Qualified {branch} source: {sha}."]
        if prerelease:
            args += ["--prerelease", "--latest=false"]
        invoke(*args)
        existing = invoke("api", endpoint)
    release = json.loads(existing)
    if release.get("tag_name") != tag or release.get("prerelease") != prerelease or release.get("draft"):
        raise RuntimeError(f"Existing release {tag} does not match the {branch} channel")
    if assets:
        uploaded = {asset["name"]: asset for asset in release.get("assets", [])}
        if set(uploaded) != {Path(file).name for file in assets}:
            raise RuntimeError("Release artifact names do not match qualified build")
        for file in assets:
            with open(file, "rb") as stream:
                digest = "sha256:" + hashlib.file_digest(stream, "sha256").hexdigest()
            if uploaded[Path(file).name].get("digest") != digest:
                raise RuntimeError(f"Release artifact {file} digest does not match qualified build")
    print(f"Verified {branch} release {tag} at {sha}")


def require_github(server_url):
    if server_url != "https://github.com":
        raise ValueError("Publication is only permitted on GitHub")


def main():
    require_github(os.environ.get("GITHUB_SERVER_URL"))
    branch, tag = build_identity(os.environ["GITHUB_EVENT_NAME"], os.environ["GITHUB_REF"], sys.argv[1])
    if len(sys.argv) < 3:
        raise ValueError("Packaged release requires assets")
    publish(os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_SHA"], branch, tag, assets=sys.argv[2:])


if __name__ == "__main__":
    main()
