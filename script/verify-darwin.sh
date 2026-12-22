#!/bin/bash
set -euo pipefail

if [[ $# != 1 || ! $1 =~ ^[0-9]+$ ]]; then
  echo "Usage: $0 RUN_ID" >&2
  exit 1
fi
run=$1
repo=yknx4/ruby-mutation-testing
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]]
head=$(git rev-parse HEAD)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/source"
git archive "$head" | tar -x -C "$tmp/source"
spec=$(cd "$tmp/source" && ruby -e '
  spec = Gem::Specification.load("ruby-mutation-testing.gemspec")
  abort "Use native arm64 Ruby" unless spec.platform.to_s == "arm64-darwin"
  puts "v#{spec.version} #{spec.file_name}"
')
read -r tag package <<< "$spec"
test "$(git rev-parse "refs/tags/$tag^{commit}")" = "$head"
metadata=$(gh api "repos/$repo/actions/runs/$run" --jq '[.path,.event,.conclusion,.head_branch,.head_sha] | join(" ")')
if [[ $metadata != ".github/workflows/darwin-trial.yml workflow_dispatch success $tag $head" ]]; then
  echo "Expected a successful manual Darwin trial for $tag at $head" >&2
  exit 1
fi

cd "$tmp/source"
gh run download "$run" --repo "$repo" --name trial-arm64-darwin --dir pkg
(
  cd pkg
  set -- *.gem
  [[ $# == 1 && $1 == "$package" ]]
  shasum -a 256 "$package" | cmp - "$package.sha256"
)
sha=$(shasum -a 256 "pkg/$package" | cut -d ' ' -f1)
binary="$tmp/ruby-mutation-testing"
tar -xOf "pkg/$package" data.tar.gz | tar -xzOf - target/release/ruby-mutation-testing > "$binary"
test "$(lipo -archs "$binary")" = arm64
codesign --verify --strict "$binary"
xcrun vtool -show-build "$binary" | awk '
  $1 == "platform" && tolower($2) == "macos" { macos = 1 }
  $1 == "minos" && $2 ~ /^11[.]0([.]0)?$/ { minimum = 1 }
  END { exit !(macos && minimum) }
'
ruby test/package.rb
RMT_CROSS_TARGET=ruby ruby script/package.rb
ruby test/portable_package.rb
echo "Verified $package SHA-256 $sha"
echo "gh workflow run publish.yml --ref $tag -f publish=$tag -f darwin_run=$run -f darwin_sha256=$sha"
