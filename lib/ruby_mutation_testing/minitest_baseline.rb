# frozen_string_literal: true

require_relative "ci_baseline"

module RubyMutationTesting
  # Observe the normal serial run without invoking runnable_methods a second time.
  class MinitestBaseline < CIBaseline
    def self.runner = "minitest"
    def self.dependency = "minitest"

    def self.install(files:, exclude_test: [])
      return if ENV.key?("RMT_WORKER") || !configured?

      listener = new(files, exclude_test.map(&:to_s).sort)
      listener.attach
      SimpleCov.formatters [*SimpleCov.formatters, listener]
    rescue StandardError => e
      warn "Skipping Minitest baseline installation: #{e.message}"
    end

    def initialize(files, ids)
      super([], ids)
      @thread = Thread.current
      @started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      @test_files = files.map { File.expand_path(it) }
      @runner = Runner.new("output" => nil)
      @excluded_time = 0
    end

    def attach
      observer = self
      hook = Minitest.respond_to?(:run_all_suites) ? :run_all_suites : :__run
      Minitest.singleton_class.prepend(Module.new do
        define_method(:run) do |*args|
          observer.begin_run
          super(*args).tap { observer.completed(it) }
        end

        define_method(hook) do |reporter, options|
          observer.observe(reporter, options)
          super(reporter, options)
        end
      end)
    end

    def begin_run
      @invalid = true if @running || @finished || Thread.current != @thread
      @running = true
    end

    def observe(reporter, options)
      @invalid = true if @count || !serial? || options.values_at(:include, :exclude, :filter).any?
      @invalid = true unless files_loaded?
      @pending = Minitest::Runnable.runnables.flat_map do |suite|
        suite.methods_matching(/^test_/).map { |name| "minitest:#{suite}##{name}" }
      end.to_set
      @count = @pending.size
      reporter << self
    rescue StandardError
      @invalid = true
    end

    def completed(success)
      @invalid = true unless success && @running && @reported && Thread.current == @thread
      @running = false
      @finished = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    end

    def passed? = true

    def report
      @invalid = true unless observing?
      @reported = true
    end

    def prerecord(klass, name)
      @invalid = true if @active || !observing?
      @active = "minitest:#{klass}##{name}"
      @invalid = true unless @pending.delete?(@active)
      @startup ||= @formatter.snapshot
    rescue StandardError
      @invalid = true
    end

    def record(result)
      id = "minitest:#{result.klass}##{result.name}"
      @invalid = true unless observing? && @active == id && (result.passed? || result.skipped?)
      @active = nil
      save_result(id, result)
    rescue StandardError
      @invalid = true
    end

    private

    attr_reader :test_files

    def save_result(id, result)
      excluded = @metadata[:exclude_test].include?(id)
      @excluded_time += result.time if excluded
      status = result.skipped? ? "skipped" : "passed"
      @runner.record(result.source_location, excluded ? 0 : result.time,
                     id:, name: result.name, status: excluded ? "excluded" : status,)
    end

    def files_loaded?
      @test_files.any? && @test_files.uniq == @test_files && (@test_files - $LOADED_FEATURES).empty?
    end

    def serial?
      order = Minitest.respond_to?(:run_all_suites) ? :run_order : :test_order
      Minitest::Runnable.runnables.none? { it.public_send(order) == :parallel }
    end

    def observing?
      @running && !@reported && Thread.current == @thread && Process.pid == @pid
    end

    def complete?
      !@invalid && !@active && @finished && Process.pid == @pid &&
        @count.positive? && @runner.results.size == @count
    end

    def records
      [@runner.results, ((@finished - @started - @excluded_time) * 1000).round]
    end
  end
end
