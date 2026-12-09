#!/usr/bin/env bash
set -euo pipefail

version=$(cargo metadata --no-deps --locked --format-version=1 | jq -er '.packages[] | select(.name == "freehand-rust") | .version')
tag="v$version"
commit=$(git rev-parse HEAD)
if [[ $GITHUB_REF_TYPE == tag && $GITHUB_REF_NAME != "$tag" ]]; then
  echo "Tag $GITHUB_REF_NAME does not match Cargo version $version" >&2
  exit 1
fi

# Never move an existing version tag, including an annotated tag.
refs=$(git ls-remote origin "refs/tags/$tag" "refs/tags/$tag^{}")
if [[ -n $refs && $(awk 'END {print $1}' <<<"$refs") != "$commit" ]]; then
  echo "$tag already points to another commit" >&2
  exit 1
fi

cd dist
archives=()
for os in linux macos windows; do
  ext=tar.gz
  [[ $os != windows ]] || ext=zip
  for arch in arm64 x64; do
    file="freehand-$tag-$os-$arch.$ext"
    test -s "$file"
    archives+=("$file")
  done
done
sha256sum "${archives[@]}" > SHA256SUMS

release=(--repo "$GITHUB_REPOSITORY")
published=false
if details=$(gh release view "$tag" "${release[@]}" --json isDraft,targetCommitish); then
  if [[ $(jq -r .isDraft <<<"$details") == false ]]; then
    test -n "$refs"
    # Rerunning a published tag verifies its original assets without replacing them.
    gh release download "$tag" "${release[@]}" --pattern SHA256SUMS --output published-sums
    mv published-sums SHA256SUMS
    published=true
  elif [[ $(jq -r .targetCommitish <<<"$details") != "$commit" ]]; then
    echo "A draft for $tag already exists with a different target" >&2
    exit 1
  fi
else
  flags=(--draft --target "$commit" --title "Freehand Rust $tag")
  if [[ $version == *-* ]]; then flags+=(--prerelease); fi
  gh release create "$tag" "${release[@]}" "${flags[@]}" --notes "$(cat <<'NOTES'
Download the archive for your operating system and CPU. Extract it and run `freehand --version` (Windows: `.\freehand.exe --version`). Bash is required for shell commands. On Windows, install Git for Windows. The archives include the executable, Microsoft's MIT license and third-party notices. Use SHA256SUMS to verify your download.
NOTES
)"
fi

if [[ $published == false ]]; then
  gh release upload "$tag" "${release[@]}" --clobber "${archives[@]}" SHA256SUMS
fi

# Verify the complete asset set and each uploaded digest before publishing.
diff -u <(printf '%s\n' "${archives[@]}" | sort) <(awk '{print $2}' SHA256SUMS | sort)
asset_hashes=$(gh release view "$tag" "${release[@]}" --json assets --jq '.assets[] | select(.state == "uploaded") | "\(.digest | sub("^sha256:"; ""))  \(.name)"')
diff -u <({ cat SHA256SUMS; sha256sum SHA256SUMS; } | LC_ALL=C sort) <(LC_ALL=C sort <<<"$asset_hashes")
if [[ $published == false ]]; then
  gh release edit "$tag" "${release[@]}" --draft=false
fi
gh release view "$tag" "${release[@]}" --json url --jq .url
