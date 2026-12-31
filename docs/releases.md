# Publishing the UDP relay

Only [Publish stable release](https://github.com/MFSGA/tsubasa-rs/actions/workflows/release.yml)
publishes a GitHub Release. Pushes and the read-only
[Build binaries](https://github.com/MFSGA/tsubasa-rs/actions/workflows/binaries.yml)
workflow do not publish. This repository does not publish to crates.io.

## Run a release

1. Review the [release text](release-notes.md) and push the changes you
   want to ship to `master`. Leave the version files to the workflow.
2. Open **Actions → Publish stable release → Run workflow**. Choose
   `master` and select a version upgrade. Only `exact` takes a version
   in the second field. Use a stable version without a suffix.
3. Check **Preview only** and run to verify the proposed version in the
   run summary. This optional step creates no commit, tag, build or release.
4. To publish, run with **Preview only** unchecked (the default).
   The workflow calculates the version again from the selected head.

| Choice | What changes | Example from `v0.1.0` |
| --- | --- | --- |
| `patch` (default) | Increment the patch number | `v0.1.1` |
| `minor` | Increment the minor number and reset patch | `v0.2.0` |
| `major` | Increment the major number and reset minor and patch | `v1.0.0` |
| `exact` | Use the supplied version with or without the leading `v` | `v0.3.7` |

These commands preview the selection. Remove `-f dry_run=true` to publish.
Scripts that previously passed only `tag` must now also set `bump=exact`.

```sh
gh workflow run release.yml --ref master -f bump=minor -f dry_run=true
gh workflow run release.yml --ref master -f bump=exact -f tag=v0.3.7 -f dry_run=true
```

If the version changes, the workflow asks GitHub to sign a commit updating
only the root package in `Cargo.toml` and `Cargo.lock`. It checks the
parent, signature and both file hashes. The job stops if `master` has moved.
The version must be newer than all published stable releases. The workflow
never moves a tag or decreases the package version.

To prepare your own signed tag, commit both Cargo versions yourself and
push the signed tag at the current `master` commit. Use `exact` with that
version. No personal signing key goes to CI.

```mermaid
flowchart TD
    Plan[Check version and master] -->|Preview only| Summary[Show version]
    Plan -->|Publish| Candidate[Pin existing or new version commit]
    Candidate --> Tests[Check interoperability at this commit]
    Candidate --> Packages[Build four native packages at this commit]
    Tests --> Verify[Check revisions and uploaded digests]
    Packages --> Verify
    Verify --> Latest[Publish as Latest]
```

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

If a build or test fails after a version commit, the new Cargo version
stays on `master`. Fix the failure and use `exact` with the same version
to retry without an extra increment. Inspect any unpublished draft. An existing
release or draft blocks reuse of the tag. Only discard a draft after
confirming its owner and contents. If a published build needs a fix,
release a newer version. Never move a published tag.
