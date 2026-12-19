#!/usr/bin/env bash
# Build and publish a Rosemary AppImage release without GitHub Actions.
# Produces the file set cordial-release.yml would: AppImage, SOURCES.yaml,
# intoto.jsonl, SHA256SUMS (x86_64 only; aarch64 needs an arm64 host).
#
#   tools/manual-release.sh [--prerelease] [--publish] [--name-version V] REF TAG
#
# REF is any git ref (tag, branch, sha). TAG is the release tag to create.
# --name-version overrides the version used in file names (default: the one in
# Cargo.toml at REF); Cordial only installs releases whose file names carry the
# tag's own version, so use it for test builds. Without --publish the files are
# left in $OUT and nothing is uploaded. Needs nix, git, gh, python3, sha256sum.
#
# Why this is not just `nix build`: some sandboxes (and this fork's CI-less
# setup) cannot download GitHub archive tarballs, which both the flake inputs
# and nix/steamclient.nix use. Inputs are therefore fetched with git at the
# exact revisions in flake.lock and passed as path: overrides, and the Proton
# source is added to the store by hand (its hash is checked by nix, so a
# wrong tree fails loudly). See docs/manual-release.md.
set -euo pipefail

pre=; publish=; nv=
while [[ ${1:-} == --* ]]; do
  case $1 in
    --prerelease) pre=--prerelease ;;
    --publish) publish=1 ;;
    --name-version) nv=$2; shift ;;
    *) echo "unknown flag $1" >&2; exit 2 ;;
  esac
  shift
done
ref=${1:?REF}; tag=${2:?TAG}
repo=${ROSEMARY_REPO:-luohoa97/rosemary}
work=${WORK:-$HOME/rosemary-release}
OUT=${OUT:-$work/dist-$tag}
src=$(git rev-parse --show-toplevel)
mkdir -p "$work/inputs" "$OUT"

wt=$work/wt-$tag
# A plain clone, not a worktree: nix cannot read a worktree's git objects.
rm -rf "$wt"; git clone -q --no-hardlinks "$src" "$wt"
git -C "$wt" checkout -q --detach "$(git -C "$src" rev-parse "$ref")"
commit=$(git -C "$wt" rev-parse HEAD)

# 1. flake inputs by git, at the locked revisions
overrides=()
while read -r name owner repo_ rev mtime nar; do
  d=$work/inputs/$name-$rev
  if [[ ! -d $d ]]; then
    mkdir -p "$d"; git -C "$d" init -q
    git -C "$d" fetch -q --depth 1 "https://github.com/$owner/$repo_" "$rev"
    git -C "$d" checkout -q FETCH_HEAD; rm -rf "$d/.git"
    # lastModified feeds nixpkgs' version string; take it from the lock.
    find "$d" -exec touch -h -d "@$mtime" {} +
    [[ $(nix hash path --sri "$d") == "$nar" ]] || echo "warning: $name differs from flake.lock narHash" >&2
  fi
  overrides+=(--override-input "$name" "path:$d")
done < <(python3 -I - "$wt/flake.lock" <<'PY'
import json, sys
n = json.load(open(sys.argv[1]))["nodes"]
for k, v in n.items():
    l = v.get("locked")
    if l and l.get("type") == "github":
        print(k, l["owner"], l["repo"], l["rev"], l["lastModified"], l["narHash"])
PY
)

# 2. Proton headers (fetchzip of a GitHub archive): same tree via git
purl=$(sed -n 's/.*url = "\(https:\/\/github.com\/ValveSoftware\/Proton\/archive\/refs\/tags\/[^"]*\)\.zip".*/\1/p' "$wt/nix/steamclient.nix" | head -1)
if [[ -n $purl ]]; then
  ptag=${purl##*/}; p=$work/inputs/proton-$ptag
  if [[ ! -d $p ]]; then
    mkdir -p "$p"; git -C "$p" init -q
    git -C "$p" fetch -q --depth 1 https://github.com/ValveSoftware/Proton "refs/tags/$ptag"
    git -C "$p" checkout -q FETCH_HEAD; rm -rf "$p/.git"
  fi
  nix store add --mode nar --name source "$p" >/dev/null
fi

# 3. build, then check the bundle runs with no Nix store reachable
(cd "$wt" && nix build --print-build-logs -o "$work/result-$tag" "${overrides[@]}" --no-write-lock-file .#rosemary-appimage)
version=${nv:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$wt/Cargo.toml" | head -n1)}
name=Rosemary-$version-x86_64
cp -L "$work/result-$tag" "$OUT/$name.AppImage"; chmod u+w "$OUT"/*
h=$(mktemp -d); trap 'rm -rf "$h"' EXIT
# Run a copy from $h: $OUT may be a mount that drops the exec bit.
cp "$OUT/$name.AppImage" "$h/run.AppImage"; chmod +x "$h/run.AppImage"
out=$(HOME=$h ROSEMARY_PREFIX_SETUP=none APPIMAGE_EXTRACT_AND_RUN=1 "$h/run.AppImage" run /nonexistent 2>&1 || true)
grep -q "No such file" <<<"$out" || { echo "smoke test failed:"; echo "$out"; exit 1; }
(cd "$h" && APPIMAGE_EXTRACT_AND_RUN=1 "$h/run.AppImage" --appimage-extract share/doc/rosemary/SOURCES.yaml >/dev/null)
cp "$h/squashfs-root/share/doc/rosemary/SOURCES.yaml" "$OUT/$name.SOURCES.yaml"

# 4. provenance: an UNSIGNED in-toto/SLSA statement. Cordial checks that the
# subject names the file with its digest and says plainly it does not verify a
# signature; this carries none, and says so in the predicate.
python3 -I - "$OUT/$name.AppImage" "$OUT/$name.intoto.jsonl" "$repo" "$commit" "$tag" <<'PY'
import base64, hashlib, json, os, sys
img, out, repo, commit, tag = sys.argv[1:]
d = hashlib.sha256(open(img, "rb").read()).hexdigest()
stmt = {"_type": "https://in-toto.io/Statement/v1",
  "subject": [{"name": os.path.basename(img), "digest": {"sha256": d}}],
  "predicateType": "https://slsa.dev/provenance/v1",
  "predicate": {"buildDefinition": {"buildType": "https://github.com/%s/blob/cordial/docs/manual-release.md" % repo,
      "externalParameters": {"source": "git+https://github.com/%s@%s" % (repo, commit), "tag": tag},
      "resolvedDependencies": [{"uri": "git+https://github.com/%s" % repo, "digest": {"gitCommit": commit}}]},
    "runDetails": {"builder": {"id": "manual-release.sh: built by hand with Nix, NOT signed, NOT attested by Sigstore"}}}}
env = {"dsseEnvelope": {"payloadType": "application/vnd.in-toto+json",
  "payload": base64.b64encode(json.dumps(stmt).encode()).decode(), "signatures": []}}
open(out, "w").write(json.dumps(env) + "\n")
PY
cp "$OUT/$name.intoto.jsonl" "$OUT/release.intoto.jsonl"
(cd "$OUT" && sha256sum -- "$name.AppImage" "$name.SOURCES.yaml" "$name.intoto.jsonl" | sort -k2 > SHA256SUMS && cat SHA256SUMS)

if [[ -n $publish ]]; then
  gh release create "$tag" $pre --repo "$repo" --target "$commit" --title "$tag" \
    --notes "Built by hand with tools/manual-release.sh (GitHub Actions unavailable). Not Sigstore-attested; integrity is the SHA256SUMS only." \
    "$OUT"/*
else
  echo "built; not published. Files are in $OUT"
fi
