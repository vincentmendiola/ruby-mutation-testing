# frozen_string_literal: true

require "json"
require "open3"
require "tmpdir"

RUNNER = File.expand_path("../lib/ruby_mutation_testing/runner.rb", __dir__)

def run(**request)
  File.write("request.json", JSON.generate(runner: "rspec", output: "result.json", **request))
  log, status = Open3.capture2e(RbConfig.ruby, RUNNER, "request.json")
  result = JSON.parse(File.read("result.json"))
  raise "#{log} #{result}" unless status.success? && !result["error"]

  result.fetch("tests").map { |test| test.values_at("id", "status") }
end

Dir.mktmpdir do |dir|
  Dir.chdir(dir) do
    File.write("focus_spec.rb", <<~RUBY)
      RSpec.configure do |config|
        config.filter_run_including :focus
        config.run_all_when_everything_filtered = true
        config.fail_if_no_examples = true
      end
      RSpec.describe "focus" do
        it("excluded", :focus, :slow) { raise }
        it("unselected") { raise }
      end
    RUBY
    results = run(files: ["focus_spec.rb"], exclude_tag: ["slow"])
    raise results.inspect unless results == [["rspec:focus_spec.rb[1:1]", "excluded"]]

    File.write("hooks_spec.rb", <<~RUBY)
      RSpec.configure { |config| config.before(:suite) { ENV["LOADED"] = "yes" } }
      RSpec.describe("hooks") { it("excluded", :slow) { raise } }
    RUBY
    File.write("case_spec.rb", <<~RUBY)
      RSpec.describe("case") { it("runs") { raise unless ENV["LOADED"] == "yes" } }
    RUBY
    run(files: %w[case_spec.rb hooks_spec.rb], exclude_tag: ["slow"], progress: "progress")
    raise unless File.read("progress").start_with?("1 1 ")

    # Explicit IDs still override metadata exclusions when extra setup files load.
    File.write("case_spec.rb", <<~RUBY)
      RSpec.configure { |config| config.filter_run_excluding hidden: true }
      RSpec.describe("case") { it("runs", :hidden) { raise unless ENV["LOADED"] == "yes" } }
    RUBY
    id = "rspec:case_spec.rb[1:1]"
    results = run(files: %w[case_spec.rb hooks_spec.rb], tests: [id], full_suite: true, exclude_tag: ["slow"])
    raise results.inspect unless results == [[id, "passed"]]
  end
end

Dir.mktmpdir do |dir|
  Dir.chdir(dir) do
    spec = <<~RUBY
      RSpec.describe "timed examples" do
        it("slow") {}
        it("fast") {}
        it("tied") {}
        it("excluded", :skip_me) { raise }
      end
    RUBY
    file = "timed_spec.rb"
    ids = (1..3).map { |i| "rspec:#{file}[1:#{i}]" }
    request = { files: [file], tests: ids, full_suite: true, exclude_tag: ["skip_me"], bail: true }
    times = ids.zip([50, 1, 1]).to_h
    File.write(file, spec)
    actual = run(**request, fast_first: times).map(&:first)
    raise actual.inspect unless actual == ids.rotate

    ["config.order = 'random:123'", "config.register_ordering(:global) { |list| list.reverse }"].each do |setting|
      File.write(file, "RSpec.configure { |config| #{setting} }\n#{spec}")
      expected = run(**request)
      raise setting unless run(**request, fast_first: times) == expected
    end
  end
end
