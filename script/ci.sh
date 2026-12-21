#!/bin/sh
set -eu

if [ -f /etc/alpine-release ]; then
  apk add --no-cache build-base cargo git yaml-dev tzdata
fi
gem install --no-document minitest:6.1.0 rspec-core:3.13.7 rspec-expectations:3.13.6 simplecov:1.3.2 railties:8.1.4.1
gem install --no-document activerecord:8.1.4.1 sqlite3:2.10.2
if [ "$1" = benchmark ]; then
  gem install --local --no-document pkg/*.gem
  exec ruby script/benchmark.rb
fi

if [ -f /etc/debian_version ] && ! command -v cargo >/dev/null; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup.sh
  sh /tmp/rustup.sh -y --profile minimal
  export PATH="$HOME/.cargo/bin:$PATH"
fi

cargo test --locked
for file in test/runner*.rb; do ruby "$file"; done
cargo build --locked --release
ruby script/package.rb
test -f "pkg/ruby-mutation-testing-$(target/release/ruby-mutation-testing --version | awk '{print $2}')-$1.gem"
gem install --no-document json_schemer:2.5.0
ruby test/dashboard.rb
ruby test/package.rb
