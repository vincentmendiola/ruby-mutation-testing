# frozen_string_literal: true

require "English"

module RubyMutationTesting
  # Adds a result reporter while retaining the application’s Minitest autorun hooks.
  class MinitestAdapter < Minitest::AbstractReporter
    def initialize(runner)
      super()
      @runner = runner
    end

    def run(files, tests, bail, locations)
      @bail = bail
      finish_after_autorun
      require "minitest/autorun"
      files.each { |file| require File.expand_path(file) }
      reporter = self
      names = tests.map { |id| id.delete_prefix("minitest:") }
      names = names_at(locations) unless locations.empty?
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
      status = if result.skipped?
                 "skipped"
               else
                 result.passed? ? "passed" : "failed"
               end
      @runner.record(
        result.source_location, result.time, status:, message: result.failure&.message,
                                             id: "minitest:#{result.klass}##{result.name}", name: result.name,
      )
      throw :rmt_bail if @bail && status == "failed"
    end

    private

    def finish_after_autorun
      runner = @runner
      # Minitest runs after the test helper's at_exit hooks. Normalize only
      # ordinary test failures, leaving setup and runner errors fatal.
      at_exit do
        next unless $ERROR_INFO.is_a?(SystemExit)
        next if runner.output_written?

        begin
          runner.finish
        rescue StandardError => e
          runner.write(error: e.full_message)
          exit 1
        end
        exit 0
      end
    end

    def names_at(locations)
      root = "#{Dir.pwd}/"
      names = []
      Minitest::Runnable.runnables.each do |klass|
        klass.public_instance_methods.grep(/\Atest_/).each do |name|
          file, line = klass.instance_method(name).source_location
          names << "#{klass}##{name}" if file && locations.include?("#{file.delete_prefix(root)}:#{line}")
        end
      end
      raise "No Minitest tests match the selected locations" if names.empty?

      names
    end
  end
end
