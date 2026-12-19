# Manual releases without GitHub Actions

Use this when Actions is unavailable (it is currently disabled on the fork and
dispatch returns 422). `tools/manual-release.sh` builds the same Nix AppImage as
`cordial-release.yml` and writes the files Cordial's downloader looks for.

```bash
# release v0.5.21 from its tag, publish it
tools/manual-release.sh --publish v0.5.21 v0.5.21

# test build from a branch, as a prerelease (Cordial ignores prereleases)
tools/manual-release.sh --prerelease --publish --name-version 0.5.21-test1 \
  origin/claude/some-branch test-some-branch
```

Without `--publish` the files stay in `$OUT` (default `~/rosemary-release/dist-TAG`)
and you upload them with `gh release create TAG dist/*`.

## What it produces

`Rosemary-V-x86_64.AppImage`, `.SOURCES.yaml`, `.intoto.jsonl`,
`release.intoto.jsonl`, and a `SHA256SUMS`. These are the names
`cordial_update::rosemary` asks for.

## What differs from CI

- **x86_64 only.** aarch64 needs an arm64 machine.
- **No Sigstore attestation.** The `intoto.jsonl` is an unsigned SLSA statement
  that names the file and its digest and says in its builder id that it is
  unsigned. Cordial today checks the subject and `SHA256SUMS`, not a signature,
  so it installs; nothing stronger than "the owner of the release uploaded it"
  is established.
- **Not bit-identical to a CI build.** Inputs come from git rather than GitHub
  tarballs; the script restores each input's locked `lastModified` and checks its
  `narHash` against `flake.lock`, but expect a different digest from CI anyway.
- No determinism (`--rebuild`) check.

## Why the script fetches inputs itself

Some sandboxes cannot download `github.com/.../archive/*.tar.gz`, which the flake
inputs and `nix/steamclient.nix` (Proton headers) use. The script clones each
input at its locked revision, passes it as `--override-input path:...`, and adds
the Proton tree to the store by hand; nix verifies that tree against the hash in
`steamclient.nix`, so a wrong one fails rather than builds.

A cold build takes about 10 minutes on 4 cores with `cache.nixos.org` reachable.
The fork's Cachix cache is not needed.
