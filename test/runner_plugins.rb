# frozen_string_literal: true

require "json"
require "tmpdir"
require "open3"
require_relative "../lib/ruby_mutation_testing/plugins"

def verify_registration(dir, plugin, trace)
  File.write(trace, "")
  File.delete(File.join(dir, "sample.rb"))
  override = File.join(dir, "override.rb")
  File.write(override, <<~SOURCE)
    class Override
      def ignore(*) = "excluded"
    end
    RubyMutationTesting.register("sample", Override.new, replace: true)
  SOURCE
  plugins = RubyMutationTesting::Plugins.new([dir])
  raise unless plugins.ignore("x.rb", "", [{}, { "ignored" => "already" }]) == ["excluded", nil]

  plugins.close
  raise unless File.readlines(trace, chomp: true) == ["close"]

  begin
    RubyMutationTesting::Plugins.new([plugin, plugin])
    raise "Duplicate registration succeeded"
  rescue ArgumentError => e
    raise unless e.message.include?("Duplicate plugin")
  end
  raise unless File.readlines(trace, chomp: true) == %w[close close]
end

runner = File.expand_path("../lib/ruby_mutation_testing/runner.rb", __dir__)
Dir.mktmpdir do |dir|
  plugin = File.join(dir, "hooks.rb")
  trace = File.join(dir, "trace")
  File.write(plugin, <<~'SOURCE')
    class Hooks
      def log(msg) = File.open(File.join(__dir__, "trace"), "a") { it.puts(msg) }
      def check(request)
        log("check")
        "invalid mutation" if request["active"] == "bad"
      end
      def before_run(request) = log("before #{request.fetch("runner")}")
      def after_run(_request, tests) = log("after #{tests.first.fetch(:status)}")
      def close = log("close")
    end
    RubyMutationTesting.register("sample", Hooks.new)
  SOURCE
  cases = {
    "minitest" => "require 'minitest/autorun'; class Sample < Minitest::Test; def test_ok = assert(true); end",
    "rspec" => "RSpec.describe('sample') { it('passes') { expect(true).to be(true) } }",
  }
  cases.each do |framework, code|
    File.write(File.join(dir, "sample.rb"), code)
    [nil, "ok", "bad"].each do |active|
      File.write(trace, "")
      output = File.join(dir, "#{framework}-#{active}.json")
      path = File.join(dir, "request.json")
      File.write(path, JSON.generate(runner: framework, active:, output:, files: ["sample.rb"], plugins: [plugin]))
      log, status = Open3.capture2e(RbConfig.ruby, runner, path, chdir: dir)
      raise log unless status.success?

      result = JSON.parse(File.read(output))
      expected = active ? ["check"] : []
      if active == "bad"
        raise result.inspect unless result["compile_error"] && result["error"] == "invalid mutation"
      else
        expected.push("before #{framework}", "after passed")
      end
      actual = File.readlines(trace, chomp: true)
      raise [result, actual].inspect unless actual == expected + ["close"]
    end
  end

  verify_registration(dir, plugin, trace)
end
puts "Ruby plugin checks passed"
