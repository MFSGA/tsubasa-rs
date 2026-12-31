# Publishing the UDP relay

Only [Publish stable release](https://github.com/MFSGA/tsubasa-rs/actions/workflows/release.yml)
publishes a GitHub Release. Pushes and the read-only
[Build binaries](https://github.com/MFSGA/tsubasa-rs/actions/workflows/binaries.yml)
workflow do not publish. This repository does not publish to crates.io.

## Run a release

1. Update the package version in Cargo.toml and the matching entry in
   Cargo.lock. Review the [release text](release-notes.md) and push the
   signed changes to `master`. No code changes should be pending.
2. Open **Actions → Publish stable release → Run workflow**. Select
   `master` and enter the exact tag with a leading `v`. For example,
   package version `0.1.0` takes `v0.1.0`. Use a new, higher version
   for each release. A prerelease suffix is invalid.
3. Choose **Run workflow**. The CLI equivalent below reads the current
   package version. Run it only when ready to publish.

```sh
tag=$(python3 -c 'import tomllib; print("v" + tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])')
gh workflow run release.yml --ref master -f tag="$tag"
```

The workflow can create the tag at the tested commit. To use a signed
tag, create and push it at that exact commit before dispatch. A tag
pointing elsewhere stops the run. No personal signing key goes to CI.

## Check a Linux archive locally

On x86-64 or ARM64 Linux, the Nix packaging shell includes the pinned
Rust toolchain, its native musl target and a matching C compiler. Run
from a clean checkout so the recorded revision describes the build.

```sh
nix develop .#package -c bash -ec 'python3 -B scripts/package.py "$TSUBASA_TARGET" --build'
```

The smoke test runs both static commands on this host. The archive and
checksum are written to `target/dist`. This command has no GitHub side
effects.

## Checks and recovery

The release uses a successful push run of the interoperability workflow
at the same commit or runs the suite itself. The four native jobs check
both commands, the version string and seven UDP round trips before
packaging. The publisher checks names, embedded revisions and SHA-256
hashes, then compares all five uploaded digests with the local files
before publishing the draft as **Latest**.

Inspect the [latest release](https://github.com/MFSGA/tsubasa-rs/releases/latest)
and download an archive with `SHA256SUMS`. For example, on Linux x86-64,
run `sha256sum --ignore-missing -c SHA256SUMS` in the download directory.
The archive directory includes the version and `REVISION.txt` records
the commit. The download names stay the same across releases.

If a check fails, inspect the run and any unpublished draft. An existing
release or draft blocks reuse of the tag. Only discard a draft after
confirming its owner and contents. If a published build needs a fix,
release a newer version. Never move a published tag.
