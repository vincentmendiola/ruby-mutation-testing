# frozen_string_literal: true

module RubyMutationTesting
  class MinitestAdapter < Minitest::AbstractReporter
    def initialize(runner)
      super()
      @runner = runner
    end

    def run(files, tests, bail)
      @bail = bail
      runner = @runner
      # Minitest runs after the test helper's at_exit hooks. Normalize only
      # ordinary test failures, leaving setup and runner errors fatal.
      at_exit do
        next unless $!.is_a?(SystemExit)
        next if runner.output_written?
        begin
          runner.finish
        rescue StandardError => e
          runner.write(error: e.full_message)
          exit 1
        end
        exit 0
      end
      require "minitest/autorun"
      files.each { |file| require File.expand_path(file) }
      reporter = self
      names = tests.map { |id| id.delete_prefix("minitest:") }
      Minitest.singleton_class.prepend(Module.new do
        define_method(:run_all_suites) do |composite, options|
          composite << reporter
          options[:include] = /\A#{Regexp.union(names)}\z/ unless names.empty?
          catch(:rmt_bail) { super(composite, options) }
        end
      end)
    end

    def record(result)
      status = result.skipped? ? "skipped" : result.passed? ? "passed" : "failed"
      @runner.record("minitest:#{result.klass}##{result.name}", result.name, *result.source_location,
                     status, result.time, result.failure&.message)
      throw :rmt_bail if @bail && status == "failed"
    end
  end
end
