# frozen_string_literal: true

require "json"

file = "lib/ruby_mutation_testing/plugins.rb"
system(ENV.fetch("RMT_CLI", "ruby-mutation-testing"), "run", "--runner", "minitest",
       "--tests", "test/dogfood_test.rb", "--mutate", file, "--static", "ignore",
       "--concurrency", "2", "--reporters", "json,html,clear-text", exception: true,)
report = JSON.parse(File.read("reports/mutation/mutation.json"))
mutants = report.fetch("files").fetch(file).fetch("mutants")
puts mutants.map { it.fetch("status") }.tally
abort "The checker guard survived" unless mutants.any? do |mutant|
  mutant["status"] == "Killed" && mutant["mutatorName"] == "LogicalOperator" &&
  mutant.fetch("killedBy").include?("minitest:DogfoodTest#test_checker_runs_only_for_mutants")
end
