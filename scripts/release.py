"""Validate, assemble and publish one stable GitHub release from master."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import tarfile
import tomllib
import zipfile

from package import ROOT, TARGETS, VERSION, output

STABLE = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
DIST = ROOT / "target/release-assets"


def api(path, *args):
    repo = os.environ["GITHUB_REPOSITORY"]
    return json.loads(output("gh", "api", f"repos/{repo}/{path}", *args))


def version(tag):
    match = STABLE.fullmatch(tag)
    if not match:
        raise ValueError("expected a stable vMAJOR.MINOR.PATCH tag")
    parts = tuple(map(int, match.groups()))
    if max(parts) >= 1 << 64:
        raise ValueError("Cargo version numbers must fit in an unsigned 64-bit integer")
    return parts


def releases():
    pages = api("releases?per_page=100", "--paginate", "--slurp")
    return [release for page in pages for release in page]


def check(tag, sha, *, allow_bump=False):
    requested = version(tag)
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    locked = [p["version"] for p in lock["package"] if p["name"] == "tsubasa-wire-research"]
    changed = tag != "v" + VERSION
    if locked != [VERSION] or (changed and not allow_bump):
        raise ValueError(f"tag must match Cargo.toml and Cargo.lock (v{VERSION})")
    if requested < version("v" + VERSION):
        raise ValueError(f"cannot downgrade from v{VERSION}")
    if os.environ["GITHUB_REF"] != "refs/heads/master" or output("git", "rev-parse", "HEAD") != sha:
        raise ValueError("dispatch on master at the checked-out commit")
    for release in releases():
        old = release["tag_name"]
        if old == tag:
            raise ValueError(f"release or draft already exists for {tag}")
        if not release["draft"] and not release["prerelease"] and STABLE.fullmatch(old):
            if version(old) >= requested:
                raise ValueError(f"version must be newer than {old}")
    check_target(tag, sha, changing=changed)


def check_target(tag, sha, *, changing=False):
    # Support signed tags prepared by maintainers. Never move an existing tag.
    for ref in api(f"git/matching-refs/tags/{tag}"):
        if ref["ref"] != "refs/tags/" + tag:
            continue
        if changing:
            raise ValueError(f"tag {tag} already exists before the version commit")
        obj = ref["object"]
        if obj["type"] == "tag":
            obj = api("git/tags/" + obj["sha"])["object"]
        if obj["type"] != "commit" or obj["sha"] != sha:
            raise ValueError(f"tag {tag} already points elsewhere")
    if api("branches/master")["commit"]["sha"] != sha:
        raise ValueError("master moved, dispatch from the new head")


def already_tested(sha):
    runs = api("actions/workflows/interop.yml/runs?branch=master&event=push"
               f"&head_sha={sha}&status=success&per_page=1")["workflow_runs"]
    for run in runs:
        if run["head_sha"] == sha and run["conclusion"] == "success":
            print("Reusing", run["html_url"])
            return True
    return False


def archive_contents(file, prefix, windows):
    exe = ".exe" if windows else ""
    names = {"LICENSE", "NOTICE", "THIRD-PARTY.txt", "QUICKSTART.md", "REVISION.txt",
             "tsubasa-client" + exe, "tsubasa-server" + exe}
    expected = sorted(prefix + "/" + name for name in names)
    # Read metadata in place. Never extract or run binaries in the publisher.
    revision = prefix + "/REVISION.txt"
    if windows:
        with zipfile.ZipFile(file) as archive:
            if sorted(archive.namelist()) != expected or archive.testzip() is not None:
                raise ValueError(f"unexpected ZIP contents in {file}")
            return archive.read(revision)
    with tarfile.open(file, "r:gz") as archive:
        if sorted(archive.getnames()) != expected or not all(m.isfile() for m in archive):
            raise ValueError(f"unexpected tar contents in {file}")
        return archive.extractfile(revision).read()


def digest(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


def collect(source, dest, sha):
    lines = []
    dest.mkdir(parents=True)
    for target, label in TARGETS.items():
        folder = source / ("relay-" + target)
        windows = label.startswith("windows")
        suffix = ".zip" if windows else ".tar.gz"
        prefix = f"tsubasa-rs-v{VERSION}-{label}"
        archive = folder / (prefix + suffix)
        sidecar = folder / (archive.name + ".sha256")
        if set(folder.iterdir()) != {archive, sidecar}:
            raise ValueError(f"unexpected artifact set for {target}")
        checksum = digest(archive)
        if sidecar.read_text().splitlines() != [f"{checksum}  {archive.name}"]:
            raise ValueError(f"checksum mismatch for {target}")
        if archive_contents(archive, prefix, windows).decode().strip() != sha:
            raise ValueError(f"revision mismatch for {target}")
        # Keep /releases/latest/download URLs stable across new releases.
        asset = dest / ("tsubasa-rs-" + label + suffix)
        shutil.copyfile(archive, asset)
        lines.append(f"{checksum}  {asset.name}\n")
    (dest / "SHA256SUMS").write_text("".join(lines))


def publish(tag, sha):
    check(tag, sha)
    repo = os.environ["GITHUB_REPOSITORY"]
    files = sorted(DIST.iterdir())
    if len(files) != len(TARGETS) + 1 or DIST / "SHA256SUMS" not in files:
        raise ValueError("missing release assets")
    expected = {f.name: "sha256:" + digest(f) for f in files}
    notes = (ROOT / "docs/release-notes.md").read_text().replace("{tag}", tag)
    run = f"https://github.com/{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
    output("gh", "release", "create", tag, "--repo", repo, "--target", sha, "--draft",
           "--title", f"tsubasa-rs {tag}", "--notes", notes + f"\n[Build and tests]({run})\n",
           *(str(f) for f in files))
    draft, = [r for r in releases() if r["tag_name"] == tag]
    assets = {a["name"]: a["digest"] for a in draft["assets"] if a["state"] == "uploaded"}
    if (not draft["draft"] or draft["target_commitish"] not in (sha, "master") or
            len(draft["assets"]) != len(expected) or assets != expected):
        raise ValueError("unexpected draft or asset digest, inspect the unpublished release")
    check_target(tag, sha)
    result = api(f"releases/{draft['id']}", "--method", "PATCH", "-F", "draft=false",
                 "-F", "prerelease=false", "-f", "target_commitish=" + sha, "-f", "make_latest=true")
    if result["draft"] or result["prerelease"] or api(f"commits/{tag}")["sha"] != sha:
        raise ValueError("published version does not match the release candidate")
    print(result["html_url"])
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        summary.write(f"Published [{tag}]({result['html_url']}) from `{sha}`.\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["check", "collect", "publish"])
    parser.add_argument("tag", nargs="?")
    args = parser.parse_args()
    sha = os.environ.get("RELEASE_SHA") or os.environ["GITHUB_SHA"]
    if args.action == "collect":
        collect(ROOT / "target/artifacts", DIST, sha)
    elif not args.tag:
        parser.error("specify the tag")
    elif args.action == "check":
        check(args.tag, sha)
    else:
        publish(args.tag, sha)


if __name__ == "__main__":
    main()
