# The Cordial fork

This is `luohoa97/rosemary`, a fork of `microlift/rosemary` that Cordial runs
inside its own window. It is GPL-3.0-only like upstream. Everything below is
what the fork adds on top of upstream's `main`.

## What it carries

In order, oldest first. "Upstreamable" means it has no Cordial in it and could
go to `microlift/rosemary` as a pull request.

| Commit subject | Upstreamable |
|---|---|
| `metal: add presentDrawable:afterMinimumDuration: to command buffers` | yes |
| `sdl3: bind property APIs, create windows with properties, accept an external wl_display` | yes |
| `appkit: add embedded decorations, a window with no chrome and no menus` | yes |
| `cordialhost: add a GTK 4 and libadwaita host window with a subsurface helper` | no |
| `rosemary: host the first titled window in Cordial's libadwaita window` | no (`host_embed`) |
| `cordialhost: allow several host windows ...`, `sdl3: let a host say that a window it embeds is full screen`, `rosemary: host every titled window ...` | no |
| `docs: document ROSEMARY_HOST and the embedded decorations value` | no |
| `webkit: add the URL policy ...`, `webkit: add the host hook ...`, `webkit: start the engine without a private compositor ...`, `webkit: present each web view as an AdwDialog ...`, `rosemary: give the web view engine the host window ...` | no |
| `nix: vendor GTK 4 and libadwaita for the Cordial host window` | no |
| `ci: add a Cordial release workflow for the AppImage` | no |

`crates/servicemanagement` is `SMAppService` login items, which is how the
client's "launch on login" registers its menu bar helper. It keeps the state in
the guest's home and prints `rosemary-login-item: <enabled|disabled> <id>` on
stderr; Cordial turns that into an autostart entry that starts Cordial. Without
Cordial reading the line, the setting reads back correctly and starts nothing.
It has no Cordial in it and could go upstream.

`crates/cordialhost` and `crates/rosemary/src/host_embed.rs` open GTK 4,
libadwaita and libwayland-client by soname at run time, so a host without them
still starts Rosemary normally. The SDL3 and AppKit changes are general: they
only make it possible to give SDL a window with properties and an external
`wl_display`, and to ask AppKit for a window with no chrome.

## Rebasing on upstream

```bash
git remote add upstream https://github.com/microlift/rosemary.git   # once
git fetch upstream
git rebase upstream/main
cargo check -p cordialhost -p rosemary
```

Conflicts are most likely in `crates/sdl3/src/lib.rs`, `crates/appkit` and
`nix/package.nix`. `.github/workflows/release.yml` and `macos.yml` are never
edited here, so they cannot conflict; the fork's workflow is a separate file.

## Cutting a release

1. Set `version` under `[workspace.package]` in `Cargo.toml` and commit.
2. Tag it: `git tag v<version> && git push origin v<version>`.

`cordial-release.yml` builds the AppImage on x86_64 and aarch64, runs the
launcher tests, checks the build is reproducible, smoke-tests it, attests it,
and publishes a GitHub release. It refuses a tag that does not equal
`v<Cargo.toml version>`. `workflow_dispatch` builds and uploads workflow
artifacts without publishing. The Cachix cache is read-only unless
`CACHIX_AUTH_TOKEN` is set; no secret is required.

## What Cordial fetches

For version `X.Y.Z`:

| File | Purpose |
|---|---|
| `Rosemary-X.Y.Z-x86_64.AppImage`, `Rosemary-X.Y.Z-aarch64.AppImage` | the client |
| `SHA256SUMS` | both architectures, checked in the release job |
| `release.intoto.jsonl` | provenance for `SHA256SUMS` |
| `Rosemary-X.Y.Z-<arch>.intoto.jsonl` | provenance for that AppImage |
| `Rosemary-X.Y.Z-<arch>.SOURCES.yaml` | where each vendored library came from |

Verify the AppImage against `SHA256SUMS`, and `SHA256SUMS` against its
attestation, before running it.
