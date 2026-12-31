"""Plan a stable release, then optionally commit just its two Cargo versions."""
import argparse
import base64
import json
import os
import re
import subprocess
import tomllib

import release

MUTATION = """
mutation($input: CreateCommitOnBranchInput!) {
  createCommitOnBranch(input: $input) { commit { oid } }
}
"""


def resolve(current, bump, tag=""):
    major, minor, patch = release.version("v" + current)
    if bump == "exact":
        tag = tag if tag.startswith("v") else "v" + tag
    else:
        if tag:
            raise ValueError("use exact to supply a version, or leave the tag blank")
        if bump == "major":
            major, minor, patch = major + 1, 0, 0
        elif bump == "minor":
            minor, patch = minor + 1, 0
        elif bump == "patch":
            patch += 1
        else:
            raise ValueError("choose patch, minor, major or exact")
        tag = f"v{major}.{minor}.{patch}"
    if release.version(tag) < release.version("v" + current):
        raise ValueError(f"cannot downgrade from v{current}")
    return tag


def version_files(tag):
    # Keep Cargo.lock byte-for-byte identical outside the root package.
    # Verify the parsed result so a format change cannot bump a dependency.
    result = {}
    for name in ("Cargo.toml", "Cargo.lock"):
        before = (release.ROOT / name).read_bytes().decode("utf-8")
        expected = tomllib.loads(before)
        if name == "Cargo.toml":
            package = expected["package"]
            section = r"\[package\]"
        else:
            package, = [p for p in expected["package"] if p["name"] == "tsubasa-wire-research"]
            section = r"\[\[package\]\]"
        if package["name"] != "tsubasa-wire-research" or package["version"] != release.VERSION:
            raise ValueError(f"unexpected package version in {name}")
        package["version"] = tag[1:]
        pattern = (rf'^({section}\r?\nname = "tsubasa-wire-research"\r?\nversion = )'
                   rf'"{re.escape(release.VERSION)}"(?=\r?$)')
        after, count = re.subn(pattern, rf'\g<1>"{tag[1:]}"', before, flags=re.MULTILINE)
        if count != 1 or tomllib.loads(after) != expected:
            raise ValueError(f"could not update just the package version in {name}")
        if before != after:
            result[name] = after.encode()
    return result


def commit_version(base, tag, files):
    # GitHub signs this commit. expectedHeadOid rejects concurrent pushes.
    request = {
        "branch": {"repositoryNameWithOwner": os.environ["GITHUB_REPOSITORY"],
                   "branchName": "master"},
        "expectedHeadOid": base,
        "message": {"headline": f"Bump the relay version to {tag}"},
        "fileChanges": {"additions": [
            {"path": path, "contents": base64.b64encode(data).decode()}
            for path, data in files.items()
        ]},
    }
    response = subprocess.check_output(
        ["gh", "api", "graphql", "--input", "-"], text=True,
        input=json.dumps({"query": MUTATION, "variables": {"input": request}}))
    sha = json.loads(response)["data"]["createCommitOnBranch"]["commit"]["oid"]
    commit = release.api(f"commits/{sha}")
    expected = {path: subprocess.check_output(["git", "hash-object", "--stdin"],
                                             input=data).decode().strip()
                for path, data in files.items()}
    actual = {f["filename"]: f["sha"] for f in commit["files"] if f["status"] == "modified"}
    if (not commit["commit"]["verification"]["verified"] or
            [p["sha"] for p in commit["parents"]] != [base] or
            len(commit["files"]) != len(expected) or actual != expected):
        raise ValueError(f"inspect the signature, parent and Cargo files of {sha} before releasing")
    release.check_target(tag, sha)
    return sha


def run(action, bump, tag):
    tag = resolve(release.VERSION, bump, tag)
    base = os.environ["GITHUB_SHA"]
    release.check(tag, base, allow_bump=True)
    files = version_files(tag)
    message = f"v{release.VERSION} → {tag}"
    outputs = {"tag": tag}
    if action == "plan":
        message += " (version commit required)" if files else " (use existing commit)"
    elif action == "prepare":
        sha = commit_version(base, tag, files) if files else base
        tested = not files and release.already_tested(sha)
        outputs.update(sha=sha, tested=str(tested).lower())
        message += f" at {sha}"
    else:
        raise ValueError("expected plan or prepare")
    print(message)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        summary.write(f"### {message}\n")
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        for key, value in outputs.items():
            out.write(f"{key}={value}\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["plan", "prepare"])
    parser.add_argument("bump", choices=["patch", "minor", "major", "exact"])
    parser.add_argument("tag", nargs="?", default="")
    args = parser.parse_args()
    run(args.action, args.bump, args.tag)
