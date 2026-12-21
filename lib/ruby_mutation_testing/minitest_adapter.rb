# frozen_string_literal: true

module RubyMutationTesting
  class MinitestAdapter < Minitest::AbstractReporter
    def initialize(runner)
      super()
      @runner = runner
    end

    def run(files, tests, bail, locations)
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
      unless locations.empty?
        root = Dir.pwd + "/"
        Minitest::Runnable.runnables.each do |klass|
          klass.public_instance_methods.grep(/\Atest_/).each do |name|
            file, line = klass.instance_method(name).source_location
            names << "#{klass}##{name}" if file && locations.include?("#{file.delete_prefix(root)}:#{line}")
          end
        end
        raise "No Minitest tests match the selected locations" if names.empty?
      end
      hook, filter = Minitest.respond_to?(:run_all_suites) ? %i[run_all_suites include] : %i[__run filter]
      Minitest.singleton_class.prepend(Module.new do
        define_method(hook) do |composite, options|
          composite << reporter
          options[filter] = /\A#{Regexp.union(names)}\z/ unless names.empty?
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
