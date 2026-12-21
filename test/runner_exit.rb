# frozen_string_literal: true

require "fileutils"
require "json"
require "tmpdir"
require "open3"

runner = File.expand_path("../lib/ruby_mutation_testing/runner.rb", __dir__)
Dir.mktmpdir do |dir|
  Dir.chdir(dir) do
    File.write("request.json", JSON.generate(runner: "minitest", files: ["case.rb"], output: "result.json"))
    exits = ["exit 42", "Minitest.after_run { exit 42 }", "Minitest.after_run { exit 1 }"]
    %w[pass flunk].product(exits).each do |first, last|
      File.write("case.rb", <<~CODE)
        require "minitest/autorun"
        class Cases < Minitest::Test
          def self.test_order = :alpha
          def test_a = #{first}
          def test_b
            #{last}
            pass
          end
        end
      CODE
      FileUtils.rm_f("result.json")
      log, status = Open3.capture2e(RbConfig.ruby, runner, "request.json")
      raise log unless !status.success? && JSON.parse(File.read("result.json"))["error"]
    end
  end
end
