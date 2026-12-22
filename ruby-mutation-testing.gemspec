# frozen_string_literal: true

Gem::Specification.new do |spec|
  spec.name = "ruby-mutation-testing"
  spec.version = File.read("Cargo.toml").match(/^version = "([^"]+)"/)[1]
  spec.authors = ["yknx4"]
  spec.license = "LicenseRef-MITNC-1.0"
  spec.summary = "Mutation testing for Ruby and Rails with Minitest and RSpec"
  spec.homepage = "https://github.com/yknx4/ruby-mutation-testing"
  spec.required_ruby_version = ">= 4.0"
  spec.add_dependency "simplecov", "~> 1.3.2"
  spec.metadata["allowed_push_host"] = "https://rubygems.org"
  spec.metadata["rubygems_mfa_required"] = "true"

  spec.bindir = "exe"
  spec.executables = [spec.name]
  spec.files = Dir["lib/**/*.rb", "README.md", "docs/*.md", "LICENSE*"]
  next if ENV["RMT_CROSS_TARGET"] == "ruby"

  host = Gem::Platform.local
  if ENV.key?("RMT_CROSS_TARGET")
    raise "Unsupported cross target" unless ENV["RMT_CROSS_TARGET"] == "aarch64-apple-darwin"
    raise "Unsupported builder #{host}" unless [%w[x86_64 darwin], %w[aarch64 linux]].include?([host.cpu, host.os])

    host = Gem::Platform.new("arm64-darwin")
  end
  spec.platform = case [host.cpu, host.os]
                  when %w[arm64 darwin] then "arm64-darwin"
                  when %w[x86_64 linux], %w[aarch64 linux]
                    "#{host.cpu}-linux-#{host.version == "musl" ? "musl" : "gnu"}"
                  else raise "Unsupported platform #{host}"
                  end
  spec.files << "target/release/#{spec.name}"
end
