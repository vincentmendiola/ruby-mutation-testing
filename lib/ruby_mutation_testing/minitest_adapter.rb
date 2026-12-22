# frozen_string_literal: true

require "English"

module RubyMutationTesting
  # Adds a result reporter while retaining the application’s Minitest autorun hooks.
  class MinitestAdapter < Minitest::AbstractReporter
    attr_writer :completed

    def initialize(runner)
      super()
      @runner = runner
    end

    def run(files, tests, bail, locations)
      @bail = bail
      finish_after_autorun
      require "minitest/autorun"
      files.each { |file| require File.expand_path(file) }
      names = tests.map { |id| id.delete_prefix("minitest:") }
      names = names_at(locations) unless locations.empty?
      hook, filter = Minitest.respond_to?(:run_all_suites) ? %i[run_all_suites include] : %i[__run filter]
      attach(hook, filter, names)
    end

    def attach(hook, filter, names)
      reporter = self
      Minitest.singleton_class.prepend(Module.new do
        define_method(:run) do |*args|
          super(*args).tap { |result| reporter.completed = result }
        end

        define_method(hook) do |composite, options|
          composite << reporter
          options[filter] = /\A#{Regexp.union(names)}\z/ unless names.empty?
          catch(:rmt_bail) { super(composite, options) }
        end
      end)
    end

    def prerecord(klass, name)
      @runner.start_example { "minitest:#{klass}##{name}" }
      # Generated method names can contain arbitrary descriptions and arguments.
      @runner.progress do
        file, line = klass.instance_method(name).source_location
        "minitest:#{file&.delete_prefix("#{Dir.pwd}/")}:#{line}"
      end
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

    def expected_exit?(error)
      return error.success? if @completed == true

      @completed == false && @runner.failed? && error.status == 1
    end

    def finish_after_autorun
      runner = @runner
      hooks_completed = false
      Minitest.after_run { hooks_completed = true }
      # Minitest runs after the test helper's at_exit hooks. Normalize only
      # ordinary test failures, leaving setup and runner errors fatal.
      at_exit do
        next unless $ERROR_INFO.is_a?(SystemExit)
        next if runner.output_written?

        unless hooks_completed && expected_exit?($ERROR_INFO)
          runner.write(error: "Minitest did not complete normally (exit #{$ERROR_INFO.status})")
          exit 1 if $ERROR_INFO.success?
          next
        end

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
