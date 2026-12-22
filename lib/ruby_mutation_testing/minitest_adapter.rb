# frozen_string_literal: true

require "English"

module RubyMutationTesting
  # Only use stock Minitest selections for counts, CI reuse and fail-fast ordering.
  module MinitestSelection
    def self.standard?(suite, filter_owner = Minitest::Runnable.singleton_class)
      return false unless suite.method(:runnable_methods).owner == Minitest::Test.singleton_class
      return false unless standard_dispatch?(suite.method(:run_suite))

      suite.method(:methods_matching).owner == Minitest::Runnable.singleton_class &&
        suite.method(:filter_runnable_methods).owner == filter_owner
    end

    def self.standard_dispatch?(dispatch)
      if defined?(Rails::LineFiltering::MT6) && dispatch.owner == Rails::LineFiltering::MT6
        return false if Rails::TestUnit::Runner.filters.any? { |_, lines| lines.any? }

        dispatch = dispatch.super_method
      end
      dispatch&.owner == Minitest::Runnable.singleton_class
    end

    def self.standard_run?(suite, skip_dispatch = nil)
      dispatch = suite.method(:run)
      dispatch = dispatch.super_method while dispatch && dispatch.owner == skip_dispatch
      dispatch&.owner == Minitest::Runnable.singleton_class
    end

    # Let Minitest filter and shuffle once. Only inspect suites with multiple
    # selected methods, keeping the shuffled order for ties.
    def self.fast_first(durations, skip_dispatch)
      return unless durations
      return unless Minitest::Runnable.method(:filter_runnable_methods).owner == Minitest::Runnable.singleton_class

      hook = Module.new
      hook.define_method(:filter_runnable_methods) do |options = {}|
        names = super(options)
        next names unless names.size > 1 && MinitestSelection.standard?(self, hook)
        next names unless MinitestSelection.standard_run?(self, skip_dispatch) && run_order == :random

        names.sort_by.with_index { |name, i| [durations.fetch("minitest:#{self}##{name}", Float::INFINITY), i] }
      end
      Minitest::Runnable.singleton_class.prepend(hook)
    end
  end

  # Adds a result reporter while retaining the application’s Minitest autorun hooks.
  class MinitestAdapter < Minitest::AbstractReporter
    attr_writer :completed

    def initialize(runner)
      super()
      @runner = runner
    end

    def run(files, tests, locations, request)
      @bail = request["bail"]
      discovery = request["dry_run"] && request["baseline_discovery"]
      excluded = request.fetch("exclude_test", [])
      finish_after_autorun(request)
      require "minitest/autorun"
      files.each { |file| require File.expand_path(file) }
      check_reporter_hooks
      names = tests.map { |id| id.delete_prefix("minitest:") }
      names = names_at(locations) unless locations.empty?
      hook, filter = Minitest.respond_to?(:run_all_suites) ? %i[run_all_suites include] : %i[__run filter]
      skip_tests(excluded, discovery) if discovery || !excluded.empty?
      attach(hook, filter, names, request)
    end

    def attach(hook, filter, names, request)
      progress = request["progress"]
      MinitestSelection.fast_first(request["fast_first"], @skip_dispatch) if filter == :include
      reporter = self
      Minitest.singleton_class.prepend(Module.new do
        define_method(:run) do |*args|
          super(*args).tap { |result| reporter.completed = result }
        end

        define_method(hook) do |composite, options|
          composite << reporter
          reporter.report_count(options) if progress && names.empty? && filter == :include
          options[filter] = /\A#{Regexp.union(names)}\z/ unless names.empty?
          catch(:rmt_bail) { super(composite, options) }
        end
      end)
    end

    # Calling runnable_methods for a preview would reseed and shuffle Minitest.
    # Only count the stock, unfiltered selection before the first test.
    def report_count(options)
      return if options[:include] || options[:exclude]

      suites = Minitest::Runnable.runnables
      return unless suites.all? { MinitestSelection.standard?(it) }

      count = suites.sum do |suite|
        methods = suite.methods_matching(/^test_/)
        @excluded ? methods.count { !@excluded.include?("minitest:#{suite}##{it}") } : methods.size
      end
      @runner.progress(count)
    end

    def prerecord(klass, name)
      # Generated method names can contain arbitrary descriptions and arguments.
      @runner.progress do
        file, line = klass.instance_method(name).source_location
        "minitest:#{file&.delete_prefix("#{Dir.pwd}/")}:#{line}"
      end
      @runner.start_example { "minitest:#{klass}##{name}" }
    end

    def record(result)
      id = "minitest:#{result.klass}##{result.name}"
      status = if result.skipped?
                 @excluded&.include?(id) ? "excluded" : "skipped"
               else
                 result.passed? ? "passed" : "failed"
               end
      @runner.record(
        result.source_location, result.time, status:, message: result.failure&.message,
                                             id:, name: result.name,
      )
      throw :rmt_bail if @bail && status == "failed"
    end

    private

    # When minitest-reporters aliases SimpleCov's prepended run, super goes
    # straight back to run_with_hooks. Each recursion copies all coverage counters.
    def check_reporter_hooks
      return unless Minitest::Test.method_defined?(:run_without_hooks)

      hook = Minitest::Test.instance_method(:run_without_hooks).super_method
      hook = hook.super_method while hook && hook.owner != Minitest::Test
      return unless hook&.original_name == :run_with_hooks

      raise "Recursive minitest-reporters coverage hook. Skip Minitest::Reporters.use! when " \
            "ENV.key?('RMT_WORKER') and install reporters before SimpleCov.start in normal test runs."
    end

    # Observe only methods selected by Minitest, including generated tests.
    def skip_tests(ids, discovery)
      ids = ids.to_set
      @excluded = ids
      skip_result = method(:skipped_result)
      hook = Minitest.respond_to?(:run_all_suites) ? :run : :run_one_method
      @skip_dispatch = Module.new do
        define_method(hook) do |klass, name, reporter|
          excluded = ids.include?("minitest:#{klass}##{name}")
          next super(klass, name, reporter) unless discovery || excluded

          reporter.synchronize { reporter.record(skip_result.call(klass, name, excluded)) }
        end
      end
      # parallelize_me! overrides dispatch on the suite, bypassing Runnable.
      # Suite and method names can both contain '#', so match the whole ID.
      Minitest::Runnable.runnables.each { |suite| suite.singleton_class.prepend(@skip_dispatch) }
    end

    def skipped_result(klass, name, excluded)
      # Report a skip through Minitest so even an excluded-only location
      # counts as a matched filter, without running setup or the test body.
      result = Minitest::Result.new(name)
      result.klass = klass.name
      result.source_location = klass.instance_method(name).source_location
      result.time = 0
      message = excluded ? "Excluded from mutation testing" : "Discovery"
      result.failures << Minitest::Skip.new(message)
      result
    end

    def expected_exit?(error)
      return error.success? if @completed == true

      @completed == false && @runner.failed? && error.status == 1
    end

    def baseline_metadata(request)
      return {} unless request["config_root"]

      require_relative "minitest_baseline"
      { baseline_runtime: MinitestBaseline.runtime(rails: request["rails"], root: request.fetch("config_root")) }
    end

    def finish_after_autorun(request)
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
          runner.finish(**baseline_metadata(request))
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
