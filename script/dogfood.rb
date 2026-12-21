# frozen_string_literal: true

require "json"

PLUGINS = "lib/ruby_mutation_testing/plugins.rb"
LAUNCHER = "lib/ruby_mutation_testing.rb"

def operator_location(source, statement, operator)
  lines = source.lines
  matches = lines.each_index.select { |i| lines[i].strip == statement }
  abort "Expected one line containing #{statement}" unless matches.one?

  line = matches.first + 1
  column = lines.fetch(line - 1).index(operator) + 1
  {
    "start" => { "line" => line, "column" => column },
    "end" => { "line" => line, "column" => column + operator.length },
  }
end

def verify_kill(file, location, rule, replacement, test)
  mutants = file.fetch("mutants").select do |mutant|
    mutant["location"] == location && mutant["mutatorName"] == rule && mutant["replacement"] == replacement
  end
  abort "Expected one #{rule} mutation at #{location}" unless mutants.one?

  mutant = mutants.first
  return if mutant["status"] == "Killed" && mutant.fetch("killedBy").include?(test)

  abort "#{test} did not kill #{rule} at #{location} (#{mutant["status"]})"
end

system(ENV.fetch("RMT_CLI", "ruby-mutation-testing"), "run", "--runner", "minitest",
       "--tests", "test/dogfood_test.rb", "--mutate", "#{PLUGINS},#{LAUNCHER}", "--static", "ignore",
       "--concurrency", "2", "--no-bail", "--reporters", "json,html,clear-text", exception: true,)
files = JSON.parse(File.read("reports/mutation/mutation.json")).fetch("files")
files.each { |path, file| puts "#{path}: #{file.fetch("mutants").map { it.fetch("status") }.tally}" }

plugins = files.fetch(PLUGINS)
site = operator_location(plugins.fetch("source"), 'return if request["active"].to_s.empty? && !request["mutant"]', "&&")
verify_kill(plugins, site, "LogicalOperator", "||", "minitest:DogfoodTest#test_checker_runs_only_for_mutants")

launcher = files.fetch(LAUNCHER)
signal = operator_location(launcher.fetch("source"), "status.exitstatus || (128 + status.termsig)", "+")
verify_kill(launcher, signal, "ArithmeticOperator", "-", "minitest:LauncherTest#test_returns_signal_status")
