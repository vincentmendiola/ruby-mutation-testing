# frozen_string_literal: true

require "fileutils"
require "json"
require "open3"
require "tmpdir"

require_relative "../lib/ruby_mutation_testing/runner"

timings = RubyMutationTesting.parse_request(JSON.generate(tests: %w[b a], fast_first: [9, 3]))
raise timings.inspect unless timings["fast_first"] == { "b" => 9, "a" => 3 }

# The launcher's test double must not intercept the probe's PID check.
RubyMutationTesting.const_set(:Process, Object.new)
raise "Probe lost its runner" unless RubyMutationTesting.record_probe?(0)

RubyMutationTesting.send(:remove_const, :Process)

# Pause one start callback at the thread snapshot and start a second example.
tracker = RubyMutationTesting::ProbeTracker.new
paused = Queue.new
resume = Queue.new
example = Thread.new do
  starting = TracePoint.new(:c_call) do |event|
    next unless event.method_id == :list && event.self == Thread

    paused << true
    resume.pop
  end
  starting.enable(target_thread: Thread.current) { tracker.start }
  RubyMutationTesting.record_probe?(1)
  tracker.finish("first")
end
raise "Missing start snapshot" unless paused.pop(timeout: 5)

tracker.start
RubyMutationTesting.record_probe?(1)
resume << true
example.value
tracker.finish("second")
raise tracker.counts.inspect unless tracker.counts.empty?

# Force a live child to visit the same switch and finish during aggregation.
tracker = RubyMutationTesting::ProbeTracker.new
tracker.start
ready = Queue.new
release = Queue.new
child = Thread.new do
  RubyMutationTesting.record_probe?(1)
  ready << true
  release.pop
  RubyMutationTesting.record_probe?(1)
end
ready.pop
merging = TracePoint.new(:c_call) do |event|
  next unless event.defined_class == Hash && event.method_id == :each && child.alive?

  release << true
  child.value
end
merging.enable(target_thread: Thread.current) { tracker.finish("example") }
raise tracker.counts.inspect if child.alive? || !tracker.counts.empty?

runner = File.expand_path("../lib/ruby_mutation_testing/runner.rb", __dir__)
cases = {
  "minitest" => ["test/age_test.rb", <<~'RUBY_CASE'],
    require "minitest/autorun"
    require "age"
    class AgeTest < Minitest::Test
      [18, 21].each { |age| define_method("test_#{age}") { assert adult?(age), "adult #{age}" } }
      def test_skipped = skip("pending")
    end
  RUBY_CASE
  "rspec" => ["spec/age_spec.rb", <<~'RUBY_CASE'],
    require "age"
    RSpec.describe "age" do
      [18, 21].each { |age| it(age.to_s) { expect(adult?(age)).to be(true), "adult #{age}" } }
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

def outcome(result)
  result.fetch("tests").map { it.values_at("id", "status") }
end

def verify_summary_selection(invoke, id)
  passed = invoke.call(active: "good", failures_only: true, tests: [id])
  raise passed.inspect if passed["error"]
  raise passed.inspect unless passed["tests"] == [] && passed.dig("summary", "completed") == 1

  missing = id.sub(/18|21|1:\d/, "999")
  partial = invoke.call(active: "good", failures_only: true, tests: [id, missing])
  raise partial.inspect unless partial.fetch("error").include?("Missing tests: #{[missing]}")
end

def verify_failures(failed, ids)
  raise failed.inspect if failed["error"]
  raise failed.inspect unless outcome(failed).sort == ids.sort.map { [it, "failed"] }
  raise failed.inspect unless failed.fetch("tests").map { it.fetch("message") }.sort == ["adult 18", "adult 21"]
end

def verify_summary(invoke, baseline, ids)
  verify_summary_selection(invoke, ids.first)
  failed = invoke.call(active: "bad", failures_only: true, tests: baseline.map { it["id"] })
  verify_failures(failed, ids)

  duration = failed["tests"].sum { it.fetch("duration_ms") }
  summary = failed.fetch("summary")
  raise failed.inspect unless summary.values_at("completed", "skipped", "duration_ms") == [2, 1, duration]
end

def verify_isolation(dir, invoke, output, id)
  order = %w[bad good]
  jobs = (order + order.reverse + order).map.with_index do |active, index|
    { active:, tests: [id], bail: true, output: File.join(dir, "job-#{index}") }
  end
  fresh = jobs.map { outcome(invoke.call(**it.except(:output))) }
  expected = jobs.map { [[id, it[:active] == "bad" ? "failed" : "passed"]] }
  raise fresh.inspect unless fresh == expected

  verify_preload(invoke, output, jobs, fresh) if RUBY_PLATFORM.include?("linux")
end

def verify_preload(invoke, output, jobs, fresh)
  invoke.call(preload: true, input: jobs.map { "#{JSON.generate(it)}\n" }.join)
  raise unless File.exist?("#{output}.ready")

  statuses = jobs.map do |job|
    raise unless File.exist?("#{job[:output]}.done")

    outcome(JSON.parse(File.read(job[:output])))
  end
  raise statuses.inspect unless statuses == fresh
end

def verify_minitest_order(path, invoke)
  File.open(path, "a") { |file| file.puts 'ENV["SEED"] = "1"' }
  ids = %w[minitest:AgeTest#test_18 minitest:AgeTest#test_21]
  ordered = invoke.call(active: "good", bail: true, tests: ids, fast_first: [9, 1],
                        exclude_test: ["minitest:AgeTest#test_skipped"],)
  raise ordered.inspect unless outcome(ordered).map(&:first) == ids.reverse
end

def verify_minitest_progress(path, invoke)
  progress = File.join(File.dirname(path), "progress")
  # The generated methods share one source location, and a skip still completes.
  result = invoke.call(progress:, exclude_test: ["minitest:AgeTest#test_18"])
  raise result.inspect unless File.read(progress).start_with?("2 2 minitest:")

  File.open(path, "a") do |file|
    file.puts <<~RUBY_CASE
      class AgeTest
        def self.runnable_methods
          raise "second discovery" if @discovered
          @discovered = true
          ["test_21"]
        end
      end
    RUBY_CASE
  end
  result = invoke.call(progress:)
  raise result.inspect unless outcome(result) == [["minitest:AgeTest#test_21", "passed"]]
  raise File.read(progress) unless File.read(progress).start_with?("1  minitest:")
end

def verify_minitest_exclusions(path, invoke)
  File.write(path, <<~RUBY_CASE)
    require "minitest/autorun"
    class ParallelTest < Minitest::Test
      parallelize_me!
      def initialize(name)
        raise "excluded initializer ran" unless name == "test_fast"
        super
      end
      def test_fast = assert(true)
      def test_slow = flunk
      def test_unselected = flunk
    end
    describe "Fee#total" do
      it("expensive") { flunk }
    end
  RUBY_CASE
  fast, slow, other = %w[fast slow unselected].map { "minitest:ParallelTest#test_#{it}" }
  discovery = invoke.call(dry_run: true, baseline_discovery: true, locations: %w[test/age_test.rb:8 test/age_test.rb:9],
                          exclude_test: [fast],)
  raise discovery.inspect unless outcome(discovery).sort == [[fast, "excluded"], [slow, "skipped"]]

  mixed = invoke.call(tests: [fast, slow], exclude_test: [slow, other])
  raise mixed.inspect unless outcome(mixed).sort == [[fast, "passed"], [slow, "excluded"]]

  spec = "minitest:Fee#total#test_0001_expensive"
  raise unless outcome(invoke.call(tests: [spec], exclude_test: [spec])) == [[spec, "excluded"]]

  only = invoke.call(tests: [slow], exclude_test: [slow])
  raise only.inspect unless outcome(only) == [[slow, "excluded"]] && only.dig("tests", 0, "line") == 9
end

cases.each do |framework, (file, source)|
  Dir.mktmpdir do |dir|
    Dir.mkdir(File.join(dir, File.dirname(file)))
    Dir.mkdir(File.join(dir, "lib"))
    File.write(File.join(dir, file), source)
    File.write(File.join(dir, "lib/age.rb"), <<~CODE)
      def adult?(age)
        raise "state leaked" if ENV["RMT_ACTIVE"] && $visited == age
        $visited = age
        ENV["RMT_ACTIVE"] != "bad" && (if self; nil; else; nil; end; age >= 18)
      end
      raise "worker number lost" unless ENV["TEST_ENV_NUMBER"] == "2"
      adult?(18) unless ENV.key?("RMT_ACTIVE")
    CODE
    output = File.join(dir, "result.json")
    coverage = File.join(dir, "coverage")
    request = File.join(dir, "request.json")
    invoke = lambda do |active: nil, input: "", **opts|
      FileUtils.rm_f(output)
      File.write(request, JSON.generate(runner: framework, files: [file], output:, active:, **opts))
      env = { "RMT_ACTIVE" => active, "TEST_ENV_NUMBER" => "2" }
      log, status = Open3.capture2e(env, RbConfig.ruby, runner, request,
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

    missing = invoke.call(tests: [ids.first.sub(/18|21|1:\d/, "999")])
    raise missing.inspect unless missing["error"]

    verify_summary(invoke, baseline, ids)
    verify_isolation(dir, invoke, output, ids.first)
    next unless framework == "minitest"

    path = File.join(dir, file)
    verify_minitest_order(path, invoke)
    verify_minitest_progress(path, invoke)
    verify_minitest_exclusions(path, invoke)
  end
end
