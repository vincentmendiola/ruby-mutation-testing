# frozen_string_literal: true

require "fileutils"
require "json"
require "tmpdir"

# Twenty methods with a body deletion, two forced conditions and two flipped literals each.
def write_application
  FileUtils.mkdir_p(%w[config app/models test spec])
  File.write("Gemfile", <<~CODE)
    source "https://rubygems.org"
    gem "railties", "~> 8.1.0"
    gem "simplecov"
    gem "minitest"
    gem "rspec-core"
    gem "rspec-expectations"
  CODE
  File.write("config/application.rb", <<~CODE)
    require "rails"
    class BenchmarkApp < Rails::Application
      config.eager_load = false
      config.root = Dir.pwd
    end
  CODE
  File.write("config/environment.rb", <<~CODE)
    require_relative "application"
    BenchmarkApp.initialize!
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
    file.puts "values = 20.times.map { |j| Subject.public_send(:\"check_\#{j}\", #{index.even?}) }"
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
  adapter = File.expand_path("../lib/ruby_mutation_testing/runner.rb", __dir__)
  request = { runner:, files:, rails: true, coverage_dir: "coverage", output: "baseline.json" }
  File.write("request.json", JSON.generate(request))
  # The imported report needs line counts and test attribution. Avoid copying
  # framework counters for each test. The application model is lazy-loaded.
  system({ "RAILS_ENV" => "test" }, "bundle", "exec", "ruby", "-r./config/environment", adapter,
         "request.json", out: File::NULL, exception: true,)
  tests = JSON.parse(File.read("baseline.json")).fetch("tests")
  abort "Invalid baseline" unless tests.size == 50_000 && tests.all? { it["status"] == "passed" }
end

def verify_outcomes(mutants, expected)
  abort "Unexpected mutations" unless mutants.map { it.fetch("id") }.uniq.size == 100 &&
                                      mutants.size == 100 && mutants.all? { it.fetch("status") == expected }
  abort "Incorrect test union" unless mutants.flat_map { it.fetch("coveredBy") }.uniq.size == 30
end

def measure(runner, survive)
  preload = RUBY_PLATFORM.include?("linux") ? "required" : "off"
  cli = "ruby-mutation-testing"
  source = "app/models/subject.rb"
  glob = runner == "minitest" ? "test/**/*_test.rb" : "spec/**/*_spec.rb"
  Array.new(survive ? 1 : 5) do
    report = "reports/mutation/mutation.json"
    FileUtils.rm_f(report)
    started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    system(cli, "run", "--runner", runner, "--coverage-file", File.realpath("coverage/coverage.json"),
           "--tests", glob, "--pr", "HEAD^", "--static", "ignore", "--concurrency", "4",
           "--reporters", "json", "--preload", preload, exception: true,)
    elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - started
    mutants = JSON.parse(File.read(report)).fetch("files").fetch(source).fetch("mutants")
    verify_outcomes(mutants, survive ? "Survived" : "Killed")
    puts "#{runner} #{elapsed.round(3)}s"
    elapsed
  end
end

results = {}
%w[minitest rspec].each do |runner|
  results[runner] = { "workers" => 4, "suite_size" => 50_000, "selected_tests" => 30, "mutants" => 100,
                      "coverage_seconds" => [], }
  [false, true].each do |survive|
    Dir.mktmpdir("rmt-benchmark") do |root|
      times = Dir.chdir(root) do
        started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
        generate_coverage(runner, survive)
        results[runner]["coverage_seconds"] << (Process.clock_gettime(Process::CLOCK_MONOTONIC) - started)
        measure(runner, survive)
      end
      results[runner][survive ? "all_survive" : "seconds"] = times
    end
  end
  results[runner]["median"] = results[runner]["seconds"].sort[2]
  File.write("benchmark.json", JSON.pretty_generate(results))
end
abort "Median exceeded two minutes" unless results.values.all? { it["median"] < 120 }
