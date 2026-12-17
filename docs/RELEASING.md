# Releasing StateRoot

Use the standalone repository for production releases.

## Versioning

Pre-1.0: minor versions per milestone (0.1.0 = M1–M4). After 1.0: semver.

## Checklist

1. Gate locally: `cargo fmt --all -- --check &&
   cargo clippy --workspace --all-targets -- -D warnings &&
   cargo test --workspace` — all green on a clean tree.
2. Update `CHANGELOG.md` (move the milestone notes into a versioned entry,
   date it).
3. Bump `version` in the workspace `Cargo.toml` (`[workspace.package]`).
4. Record the tested commit with `git rev-parse HEAD`. Before tagging, verify
   that local `main` points to that exact commit. When working in an isolated
   checkout, fast-forward the primary checkout with `git merge --ff-only`
   from the tested revision. Preserve unrelated local edits and verify
   overlapping paths before continuing. Tag the tested commit and publish
   the same commit and tag on GitHub and Gitee.
   A commit message containing `[skip tests]`
   skips fmt/clippy/test and the rolling `nightly` prerelease. Tagged `v*`
   pushes skip those jobs and run `build-release` + `release` only.
   Ordinary `main` pushes publish the rolling `nightly` preview after tests.
   Install it with `stateroot self-update --tag nightly`. Production stays
   on the latest `v*` GitHub release (`stateroot self-update`, no `--tag`).
5. CI (`release` job) builds `stateroot-linux-x64`, `stateroot-linux-arm64`,
   `stateroot-macos-aarch64` and `stateroot-windows-x64.exe`, plus `StateRootSetup-x64.msi`, the
   verified `stateroot-vscode-<extension-version>.vsix`, and
   `stateroot-extension.json`, and attaches them with `checksums.txt`
   and the install scripts. Linux is linked with
   `cargo zigbuild` for **glibc 2.17** (Ubuntu 16.04 / Debian 9 / RHEL 7
   and newer); `packaging/linux/check-glibc.sh` fails the job if the binary
   needs a newer glibc. Windows Authenticode
   signing runs only when the GitHub `release` environment variable
   `AZURE_ARTIFACT_SIGNING_ENABLED` is `true`.
   The VSIX is the same byte-identical artifact used for GitHub
   reconciliation, VS Code Marketplace, and Open VSX/Cursor. Publishing
   that VSIX to either registry is an owner-authorized operation and is
   never implied by attaching it to a GitHub release.
6. Smoke-test the attached binary on a scratch project:
   `stateroot init && stateroot snap && stateroot doctor` — the doctor run
   must pass with zero config and zero keys (deterministic first-run UX).
   Then `stateroot editor status` should report each detected editor
   against the release-declared extension version; `stateroot editor reconcile`
   is the explicit retry if an automatic install/update left a target
   missing or stale.
7. Verify the public downloads and checksums independently on both hosts.
   Confirm the Gitee downloads resolve without GitHub. Record any pending
   platform explicitly until its package is available.
8. From the primary checkout, run `git fetch --no-tags origin main` and
   `sh packaging/verify-release-sync.sh "$tag" "$tested_commit"` using the
   stable tag and the commit recorded in step 4. The check compares local
   `main`, `origin/main` and the local tag with the live branch and tag on
   both hosts. A mismatch or unreachable host leaves verification incomplete.
   Never reset a working tree, move an existing release tag or force a push
   to make the check pass. Record the result in the project checkpoint.
9. Announce in README if the feature map changed materially.

## Notes

- Binaries are statically self-contained (vendored libgit2); users need
  nothing installed but git.
- Release artifacts carry no provider keys, ever. The synthesis layer always
  asks for the user's own key at runtime.
