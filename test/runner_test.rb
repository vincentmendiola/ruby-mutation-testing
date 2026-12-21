# frozen_string_literal: true

require "fileutils"
require "json"
require "open3"
require "tmpdir"

runner = File.expand_path("../lib/ruby_mutation_testing/runner.rb", __dir__)
cases = {
  "minitest" => ["test/age_test.rb", <<~'RUBY_CASE'],
    require "minitest/autorun"
    require "age"
    class AgeTest < Minitest::Test
      [18, 21].each { |age| define_method("test_#{age}") { assert adult?(age) } }
      def test_skipped = skip("pending")
    end
  RUBY_CASE
  "rspec" => ["spec/age_spec.rb", <<~RUBY_CASE],
    require "age"
    RSpec.describe "age" do
      [18, 21].each { |age| it(age.to_s) { expect(adult?(age)).to be(true) } }
      xit("pending") {}
    end
  RUBY_CASE
}

def verify_coverage(coverage, location)
  report = JSON.parse(File.read(File.join(coverage, "coverage.json")))
  raise report.inspect unless report.fetch("contexts").include?(location)
  raise report.inspect unless report.dig("coverage", "lib/age.rb", "contexts")&.any?

  verify_startup(coverage)
end

def verify_startup(coverage)
  startup = JSON.parse(File.read(File.join(coverage, "startup.json")))
  raise startup.inspect unless startup.dig("lines", "lib/age.rb").include?(4)

  marker = { "line" => 4, "column" => 33, "hits" => 1 }
  raise startup.inspect unless startup.dig("branches", "lib/age.rb").include?(marker)

  branches = JSON.parse(File.read(File.join(coverage, "branches.json"))).fetch("lib/age.rb")
  raise branches.inspect unless branches.include?(marker.merge("hits" => 3))
end

def verify_preload(dir, invoke, output, ids)
  jobs = %w[bad good].map do |active|
    { active:, tests: ids.take(1), output: File.join(dir, active) }
  end
  invoke.call(preload: true, input: jobs.map { "#{JSON.generate(it)}\n" }.join)
  raise unless File.exist?("#{output}.ready")

  statuses = jobs.map do |job|
    raise unless File.exist?("#{job[:output]}.done")

    JSON.parse(File.read(job[:output])).dig("tests", 0, "status")
  end
  raise statuses.inspect unless statuses == %w[failed passed]
end

cases.each do |framework, (file, source)|
  Dir.mktmpdir do |dir|
    Dir.mkdir(File.join(dir, File.dirname(file)))
    Dir.mkdir(File.join(dir, "lib"))
    File.write(File.join(dir, file), source)
    File.write(File.join(dir, "lib/age.rb"), <<~CODE)
      def adult?(age)
        raise "state leaked" if ENV["RMT_ACTIVE"] && $visited
        $visited = true
        ENV["RMT_ACTIVE"] != "bad" && (if self; nil; else; nil; end; age >= 18)
      end
      adult?(18) unless ENV.key?("RMT_ACTIVE")
    CODE
    output = File.join(dir, "result.json")
    coverage = File.join(dir, "coverage")
    request = File.join(dir, "request.json")
    invoke = lambda do |active: nil, input: "", **opts|
      FileUtils.rm_f(output)
      File.write(request, JSON.generate(runner: framework, files: [file], output:, **opts))
      log, status = Open3.capture2e({ "RMT_ACTIVE" => active }, RbConfig.ruby, runner, request,
                                    chdir: dir, stdin_data: input,)
      next if opts[:preload] && status.success?
      raise log unless File.file?(output)

      result = JSON.parse(File.read(output))
      warn result["error"] if result["error"] && opts[:locations]
      raise [result, log].inspect unless status.success? == !result.key?("error")

      result
    end

    baseline = invoke.call(coverage_dir: coverage, branches: true).fetch("tests")
    raise baseline.inspect unless baseline.map { it["status"] }.sort == %w[passed passed skipped]

    ids = baseline.select { it["status"] == "passed" }.map { it["id"] }
    raise ids.inspect unless ids.uniq.size == 2

    location = "#{file}:#{baseline.find { it["status"] == "passed" }["line"]}"
    verify_coverage(coverage, location)
    located = invoke.call(locations: [location]).fetch("tests")
    raise located.inspect unless located.map { it["id"] }.sort == ids.sort

    selected = invoke.call(tests: ids.take(1), active: "bad", bail: true).fetch("tests")
    raise selected.inspect unless selected.one? && selected.first.values_at("id", "status") == [ids.first, "failed"]

    missing = invoke.call(tests: [ids.first.sub(/18|21|1:\d/, "999")])
    raise missing.inspect unless missing["error"]

    verify_preload(dir, invoke, output, ids) if RUBY_PLATFORM.include?("linux")
  end
end
