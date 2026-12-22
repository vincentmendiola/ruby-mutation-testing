#!/bin/sh
set -eu

case "$1" in
  lint|test|benchmark)
    export GEM_HOME="$RUNNER_TEMP/ci-gems"
    export PATH="$GEM_HOME/bin:$PATH"
    ;;
esac
if [ "$1" = lint ]; then
  gem install --conservative --no-document rubocop:1.93.0
  rubocop --fail-level convention
  exec ruby test/benchmark_workflow.rb
fi

if [ -f /etc/alpine-release ]; then
  apk add --no-cache build-base cargo git yaml-dev tzdata
fi
if [ -f /etc/debian_version ] && ! command -v cargo >/dev/null; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup.sh
  sh /tmp/rustup.sh -y --profile minimal
  export PATH="$HOME/.cargo/bin:$PATH"
fi
if [ "$1" = rust ]; then
  echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"
  exit 0
fi

gem install --conservative --no-document minitest:6.1.0 rspec-core:3.13.7 rspec-expectations:3.13.6 simplecov:1.3.2 railties:8.1.4.1
gem install --conservative --no-document activerecord:8.1.4.1 sqlite3:2.10.2
if [ "$1" = verify-darwin ]; then
  test "$(uname -m)" = arm64
  expected=$(ruby -e 'print Gem::Specification.load("ruby-mutation-testing.gemspec").file_name')
  (
    cd pkg
    set -- *.gem
    test "$#" -eq 1
    test "$1" = "$expected"
    test "$(shasum -a 256 "$1")" = "$(cat "$1.sha256")"
  )
  gem install --no-document json_schemer:2.5.0
  exec ruby test/package.rb
fi
if [ "$1" = benchmark ]; then
  # Time one optimized Linux executable, without creating or installing a gem.
  cargo build --locked --release
  export PATH="$PWD/target/release:$PATH"
  exec ruby script/benchmark.rb
fi

if [ "$1" = test ]; then
  cargo test --locked
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    echo '✓ Rust unit, CLI and editor tests passed (`cargo test --locked`).' >> "$GITHUB_STEP_SUMMARY"
  fi
else
  cargo test --locked --release
  export RMT_CLI="$PWD/target/release/ruby-mutation-testing"
fi
for file in test/runner*.rb; do ruby "$file"; done
ruby test/dashboard.rb
if [ "$1" = test ]; then
  if [ "$RUNNER_OS" = Linux ]; then
    gem install --conservative --no-document pg:1.7.1
    PATH="$(pg_config --bindir):$PATH" ruby test/postgresql.rb
    RMT_CLI="$PWD/target/debug/ruby-mutation-testing" ruby script/dogfood.rb
  fi
  exit 0
fi

ruby script/package.rb
test -f "pkg/ruby-mutation-testing-$(target/release/ruby-mutation-testing --version | awk '{print $2}')-$1.gem"
gem install --no-document json_schemer:2.5.0
ruby test/package.rb
