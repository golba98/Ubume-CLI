#!/usr/bin/env bash
# Makes the archives of a GitHub release from a package `npm/build.mjs` has put together.
#
#   bash npm/archives.sh <output folder of build.mjs> <folder for the archives>
set -euo pipefail
package="$1/package"
mkdir -p "$2"
archives="$(cd "$2" && pwd)"
version="$(node -p 'JSON.parse(require("node:fs").readFileSync(process.argv[1], "utf8")).version' "$package/package.json")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
for build in "$package"/vendor/*/; do
  name="ubume-$version-$(basename "$build")"
  mkdir "$work/$name"
  cp "$build/ubume" "$package/LICENSE" "$package/THIRD-PARTY-NOTICES.txt" "$work/$name/"
  cp -R "$package/licenses" "$work/$name/licenses"
  tar -czf "$archives/$name.tar.gz" -C "$work" "$name"
done
cd "$archives"
shasum -a 256 ./*.tar.gz | sed 's# \./# #' > SHA256SUMS
cat SHA256SUMS
