# frozen_string_literal: true

require "fileutils"
require "json"
require "sqlite3"
require "tmpdir"

# Twenty methods with a body deletion, two forced conditions and two flipped literals each.
def write_application
  FileUtils.mkdir_p(%w[config app/models test spec])
  File.write("Gemfile", <<~CODE)
    source "https://rubygems.org"
    gem "railties", "~> 8.1.0"
    gem "activerecord", "~> 8.1.0"
    gem "sqlite3"
    gem "simplecov"
    gem "minitest"
    gem "rspec-core"
    gem "rspec-expectations"
  CODE
  File.write("config/application.rb", <<~CODE)
    require "rails"
    require "active_record/railtie"
    class BenchmarkApp < Rails::Application
      config.eager_load = false
      config.root = Dir.pwd
    end
  CODE
  File.write("config/environment.rb", <<~CODE)
    if ENV["RMT_BOOT_LOG"]
      File.open(ENV.fetch("RMT_BOOT_LOG"), "a") do |log|
        log.puts [ENV.fetch("RMT_WORKER"), Process.clock_gettime(Process::CLOCK_MONOTONIC)].join(" ")
      end
    end
    require_relative "application"
    BenchmarkApp.initialize!
    ActiveRecord::Base.connection_pool.with_connection { |db| db.select_value("SELECT 1") }
  CODE
  File.open("app/models/subject.rb", "w") do |source|
    source.puts "class Subject"
    20.times do |i|
      source.puts <<~CODE
        def self.check_#{i}(flag)
          flag ? true : false
        end
      CODE
    end
    source.puts "end"
  end
end

def write_assertion_input(file, index, survive)
  if index < 30
    file.puts "pool = ActiveRecord::Base.connection_pool"
    file.puts 'size = pool.with_connection { |db| db.select_value("SELECT size FROM settings") }'
    file.puts "values = size.times.map { |j| Subject.public_send(:\"check_\#{j}\", #{index.even?}) }"
    survive ? "values.size == 20" : "values == [#{index.even?}] * 20"
  else
    "#{index}.succ == #{index + 1}"
  end
end

def fixture(runner, survive)
  write_application
  # Keep the 30 selected tests in their own file, so unrelated tests need only load at discovery.
  [0...30, *(30...50_000).each_slice(500)].map.with_index do |indices, n|
    minitest = runner == "minitest"
    path = minitest ? "test/group_#{n}_test.rb" : "spec/group_#{n}_spec.rb"
    File.open(path, "w") do |file|
      file.puts 'require_relative "../config/environment"'
      file.puts minitest ? "class Group#{n}Test < Minitest::Test" : "RSpec.describe 'group #{n}' do"
      indices.each do |i|
        file.puts minitest ? "def test_case_#{i}" : "it('case #{i}') do"
        condition = write_assertion_input(file, i, survive)
        file.puts minitest ? "assert(#{condition})" : "expect(#{condition}).to be(true)"
        file.puts "end"
      end
      file.puts "end"
    end
    path
  end
end

def commit_workload
  source = "app/models/subject.rb"
  current = File.read(source)
  system("git", "init", "-q", exception: true)
  git = %w[git -c user.name=CI -c user.email=ci@example.invalid -c commit.gpgsign=false commit -qm]
  File.write(source, current.gsub("flag ? true : false", "!!flag"))
  system("git", "add", ".", exception: true)
  system(*git, "test: generate benchmark", exception: true)
  File.write(source, current)
  system(*git, "refactor: expand predicates", "--", source, exception: true)
end

def generate_coverage(runner, survive)
  files = fixture(runner, survive)
  system("bundle", "install", "--local", exception: true)
  commit_workload
  Dir.mkdir("tmp")
  SQLite3::Database.open("tmp/snapshot_test.sqlite3") do |db|
    db.execute("CREATE TABLE settings (size INTEGER)")
    db.execute("INSERT INTO settings VALUES (20)")
  end
  adapter = File.expand_path("../lib/ruby_mutation_testing/runner.rb", __dir__)
  request = { runner:, files:, rails: true, coverage_dir: "coverage", output: "baseline.json" }
  File.write("request.json", JSON.generate(request))
  # The imported report needs line counts and test attribution. Avoid copying
  # framework counters for each test. The application model is lazy-loaded.
  system({ "RAILS_ENV" => "test", "DATABASE_URL" => "sqlite3://#{Dir.pwd}/tmp/snapshot_test.sqlite3" },
         "bundle", "exec", "ruby", "-r./config/environment", adapter,
         "request.json", out: File::NULL, exception: true,)
  tests = JSON.parse(File.read("baseline.json")).fetch("tests")
  abort "Invalid baseline" unless tests.size == 50_000 && tests.all? { it["status"] == "passed" }
end

def verify_selection(mutants)
  abort "Incorrect test union" unless mutants.flat_map { it.fetch("coveredBy") }.uniq.size == 30
  abort "Expected fresh mutations" if mutants.any? { it["reused"] || it["static"] }
end

def verify_outcomes(mutants, expected)
  counts = mutants.to_h { |mutant| [mutant.fetch("id"), mutant.fetch("testsCompleted")] }
  abort "Unexpected mutations" unless counts.size == 100 && mutants.size == 100
  abort "Incorrect verdicts" unless mutants.map { it.fetch("status") }.uniq == [expected]
  abort "Incomplete survivor run" if expected == "Survived" && !counts.values.all?(30)
  counts
end

def memory_bytes
  # CI uses one Docker container for the entire workload. This includes the
  # harness, child processes and charged page cache, sampled every 50 ms.
  path = "/sys/fs/cgroup/memory.current"
  Integer(File.read(path)) if File.readable?(path)
end

def run_trial(runner, preload)
  workers = "sqlite3://#{Dir.pwd}/tmp/worker_test_{worker}.sqlite3"
  environment = { "RMT_DATABASE_URL" => workers, "RMT_BOOT_LOG" => File.expand_path("tmp/boots") }
  glob = runner == "minitest" ? "test/**/*_test.rb" : "spec/**/*_spec.rb"
  peak = memory_bytes
  sampler = Thread.new do
    while peak
      sleep 0.05
      peak = [peak, memory_bytes].max
    end
  end
  started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  (0..4).each { |id| FileUtils.cp("tmp/snapshot_test.sqlite3", "tmp/worker_test_#{id}.sqlite3") }
  system(environment, "ruby-mutation-testing", "run", "--runner", runner, "--coverage-file", "coverage/coverage.json",
         "--tests", glob, "--pr", "HEAD^", "--static", "ignore", "--concurrency", "4",
         "--reporters", "json", "--preload", preload, exception: true,)
  [started, Process.clock_gettime(Process::CLOCK_MONOTONIC) - started, peak]
ensure
  sampler&.kill&.join
end

def measure(runner, expected, preload)
  report = "reports/mutation/mutation.json"
  FileUtils.rm_f([report, "tmp/boots"])
  started, elapsed, peak = run_trial(runner, preload)
  mutants = JSON.parse(File.read(report)).fetch("files").fetch("app/models/subject.rb").fetch("mutants")
  verify_selection(mutants)
  counts = verify_outcomes(mutants, expected)
  boots = File.readlines("tmp/boots").map(&:split)
  first = boots.reject { it.first == "0" }.map { Float(it.last) }.min
  puts "#{runner} #{preload} #{expected} #{elapsed.round(3)}s"
  { seconds: elapsed, startup_through_baseline: first - started, peak_container_bytes: peak, rails_boots: boots.size,
    tests_by_mutant: counts, verdict: expected, reused: 0, }
end

def scenario(runner, survive)
  Dir.mktmpdir("rmt-benchmark") do |root|
    Dir.chdir(root) do
      started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      generate_coverage(runner, survive)
      preparation = Process.clock_gettime(Process::CLOCK_MONOTONIC) - started
      preload = RUBY_PLATFORM.include?("linux") ? "required" : "off"
      if survive
        { survivor_setup_seconds: preparation, all_survive: measure(runner, "Survived", preload) }
      else
        trials = Array.new(5) { measure(runner, "Killed", preload) }
        reference = measure(runner, "Killed", "off")
        ids = reference[:tests_by_mutant].keys.sort
        abort "Mismatched mutations" unless trials.all? { it[:tests_by_mutant].keys.sort == ids }
        { coverage_setup_seconds: preparation, trials:, fresh_processes: reference,
          median: trials.map { it[:seconds] }.sort[2], }
      end
    end
  end
end

results = {}
%w[minitest rspec].each do |runner|
  results[runner] = { workers: 4, suite_size: 50_000, selected_tests: 30, mutants: 100,
                      **scenario(runner, false), **scenario(runner, true), }
  File.write("benchmark.json", JSON.pretty_generate(results))
end
# Distinguish a measured regression from setup errors and invalid workloads in CI.
if results.values.any? { it[:median] >= 120 }
  medians = results.map { |name, result| "#{name} #{result.fetch(:median)}s" }.join(", ")
  File.open(ENV.fetch("GITHUB_OUTPUT"), "a") { |file| file.puts "regression=#{medians}" } if ENV["GITHUB_OUTPUT"]
  abort "Median reached or exceeded two minutes (#{medians})"
end
