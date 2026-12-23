# frozen_string_literal: true

require "json"

# Runs test requests and records coverage for the mutation engine.
module RubyMutationTesting
  RUNNER_PID = ::Process.pid

  # Forked children inherit the active test's counters but cannot update them.
  def self.record_probe?(id)
    return false unless ::Process.pid == RUNNER_PID

    hits = Fiber[:rmt_probe_hits]
    if hits
      counters = hits[Thread.current] ||= Hash.new(0)
      counters[id] += 1
    end
    true
  end

  # New threads inherit the creating fiber's storage. Count a child's hits only
  # if it was absent at entry and has terminated by the end of this example.
  class ProbeTracker
    def initialize
      @counts = Hash.new { |sites, id| sites[id] = Hash.new(0) }
      @lifecycle = Mutex.new
    end

    def start
      @lifecycle.synchronize do
        @overlap = true if @current
        @current = Fiber[:rmt_probe_hits] = {}
      end
      @existing = Thread.list
    end

    def finish(test_id)
      scope = Fiber[:rmt_probe_hits]
      return unless scope

      # Freeze membership before sampling liveness. A child that exits while we
      # merge counters must remain ineligible, even if it registers more hits.
      candidates = scope.dup
      outside = @existing + Thread.list
      Fiber[:rmt_probe_hits] = nil
      @lifecycle.synchronize do
        return unless scope.equal?(@current)

        @current = nil
      end
      candidates.each do |thread, hits|
        next if thread != Thread.current && outside.include?(thread)

        hits.each { |id, count| @counts[id][test_id] += count }
      end
    end

    def counts = @overlap ? {} : @counts
  end

  # SimpleCov JSON omits the byte columns needed to distinguish inline branches.
  class BranchFormatter
    def format(result)
      File.write(File.join(SimpleCov.coverage_path, "branches.json"), JSON.generate(branches(result)))
    end

    def branches(result)
      files = {}
      project_files(result.original_result) { |path, counts| files[path] = conditions(counts) }
      files
    end

    # Peek at SimpleCov's live counters without stopping or clearing them.
    def startup
      File.write(File.join(SimpleCov.coverage_path, "startup.json"), JSON.generate(snapshot))
    end

    def snapshot
      lines = {}
      branches = {}
      project_files(Coverage.peek_result) do |path, counts|
        hits = counts.fetch(:lines).each_index.select { |i| counts[:lines][i].to_i.positive? }
        lines[path] = hits.map(&:succ) unless hits.empty?
        entered = conditions(counts).select { it[:hits].positive? }
        branches[path] = entered unless entered.empty?
      end
      { lines:, branches: }
    end

    private

    def project_files(data)
      root = "#{SimpleCov.root}/"
      data.each do |path, counts|
        yield path.delete_prefix(root), counts if path.start_with?(root)
      end
    end

    def conditions(counts)
      branches = counts[:branches] || counts["branches"] || {}
      branches.filter_map do |key, arms|
        type, _, line, column = SimpleCov::SourceFile::RubyDataParser.call(key)
        { line:, column:, hits: arms.values.sum } if type == :if
      end
    end
  end

  # The connection notification fires after Rails caches the pool configuration
  # and is skipped on retries. Check the exact configuration before registration.
  WorkerDatabase = Data.define(:urls, :shared) do
    def self.install_for(request)
      shared = request.fetch("shared_read_only", [])
      if request["rails_slots"]
        require_relative "database_slots"
        endpoints = request["slot_databases"]
      else
        endpoints = worker_urls(request.fetch("database_names", []))
        return unless endpoints
      end

      require "active_support"
      new(endpoints, shared).install
    end

    def self.worker_urls(names)
      if names.size <= 1
        url = ENV["RMT_DATABASE_URL"]&.sub("{worker}", ENV.fetch("RMT_WORKER"))
        return url || ENV.fetch("DATABASE_URL", nil)
      end

      names.to_h do |name|
        key = name == "primary" ? "RMT_DATABASE_URL" : "RMT_#{name.upcase}_DATABASE_URL"
        [name, ENV.fetch(key).sub("{worker}", ENV.fetch("RMT_WORKER"))]
      end
    end

    def install
      guard = self if urls
      readers = shared
      hook = Module.new do
        private

        define_method(:resolve_pool_config) do |*args, **kwargs|
          super(*args, **kwargs).tap do |pool|
            # Discovery and serial runs can depend on Rails.application in database.yml ERB.
            # Resolve once the application exists, still before registering the first pool.
            guard ||= WorkerDatabase.new(DatabaseSlots.current(readers), readers)
            guard.check(pool.db_config)
          end
        end
      end
      ActiveSupport.on_load(:active_record) do
        handler = ActiveRecord::ConnectionAdapters::ConnectionHandler
        raise "Unsupported Rails connection handler" unless handler.private_method_defined?(:resolve_pool_config)

        handler.prepend(hook)
      end
    end

    def check(config)
      url = urls.is_a?(Hash) ? named_url(config) : urls
      read_only = shared.include?(config.name)
      unless matches?(config, url, read_only)
        raise "Active Record did not select the worker database. Check database.yml and named database URLs."
      end
      return unless read_only

      require_relative "read_only_database"
      config.extend(ReadOnlyDatabase)
    end

    private

    def matches?(config, url, read_only)
      return DatabaseSlots.matches?(config, url) if url.is_a?(Array)

      expected = ActiveRecord::DatabaseConfigurations::UrlConfig.new("test", "primary", url)
      endpoint = %i[adapter database host hostaddr port socket service]
      endpoint << :username if read_only
      config.configuration_hash.values_at(*endpoint) == expected.configuration_hash.values_at(*endpoint)
    end

    def named_url(config)
      return urls.fetch(config.name) if config.env_name == "test" && urls.key?(config.name)

      raise "Missing worker database template for #{config.name}"
    end
  end

  # Send each test ID once, then restore the duration map before plugin hooks.
  def self.parse_request(json)
    request = JSON.parse(json)
    times = request["fast_first"]
    if times.is_a?(Array)
      tests = request.fetch("tests")
      raise "Mismatched example timings" unless tests.size == times.size

      request["fast_first"] = tests.zip(times).to_h
    end
    request
  end

  # The Rust supervisor starts this process as a Linux child subreaper.
  module Preloader
    class UnsafeThreads < RuntimeError; end

    private

    def preload
      raise "Preloading requires Linux" unless RUBY_PLATFORM.include?("linux")
      raise "Generate coverage in a fresh process" if @request["coverage_dir"]

      ENV.delete("RMT_ACTIVE")
      require File.expand_path("config/environment") if @request["rails"]
      ActiveRecord::Base.connection_handler.clear_all_connections! if defined?(ActiveRecord::Base)
      wait_for_safe_threads
      raise "Unsafe preload: application spawned children" unless child_pids.empty?

      File.write("#{@output}.ready", "")
      $stdin.each_line { |line| run_child(RubyMutationTesting.parse_request(line)) }
    rescue UnsafeThreads => e
      write(error: e.message)
      exit 1
    end

    # Active Record marks its reaper inside the new thread. Allow it to
    # initialize before rejecting the worker, without relaxing the check.
    def wait_for_safe_threads
      10.times do
        return if unsafe_threads.empty?

        sleep 0.01
      end
      threads = unsafe_threads
      return if threads.empty?

      message = "Unsafe preload: background threads present"
      message += " (#{threads.first(8).map { thread_label(it) }.join(", ")})" if @request&.fetch("verbose", false)
      raise UnsafeThreads, message
    end

    def thread_label(thread)
      label = thread.name || thread_source(thread)
      return "unnamed" unless label&.ascii_only? && label.match?(/\A[\w .:-]+\z/)

      label[0, 64]
    end

    def thread_source(thread)
      path = thread.backtrace_locations&.rfind { it.path&.end_with?(".rb") }&.path
      File.basename(path) if path
    end

    # Rails discards pools after fork and marks its own reaper safe.
    def unsafe_threads
      Thread.list.reject do |thread|
        thread == Thread.current || (thread.name == "AR Pool Reaper" && thread.thread_variable_get(:fork_safe))
      end
    end

    def child_pids
      File.read("/proc/self/task/#{::Process.pid}/children").split.map { Integer(it) }
    end

    # Linux reparents each orphan to this worker. Repeat after each generation
    # until wait confirms no children remain, even if a /proc snapshot raced exit.
    def reap_descendants
      loop do
        next if ::Process.wait(-1, ::Process::WNOHANG)

        child_pids.each do |pid|
          ::Process.kill("KILL", pid)
          ::Process.wait(pid)
        rescue Errno::ESRCH, Errno::ECHILD
          next
        end
      end
    rescue Errno::ECHILD
      nil
    end

    def run_child(job)
      output = job.fetch("output")
      pid = fork do
        $stdin.reopen(File::NULL)
        ENV["RMT_ACTIVE"] = job.fetch("active")
        @request.merge!(job)
        @output = output
        execute
      rescue StandardError, ScriptError => e
        write(error: e.full_message)
        exit 1
      end
      _, status = ::Process.wait2(pid)
      reap_descendants
      if !File.file?(output) || (!status.success? && !JSON.parse(File.read(output))["error"])
        File.write(output, JSON.generate(tests: [], error: "Worker child failed: #{status}"))
      end
      File.write("#{output}.done", "")
    end
  end

  # Keep one complete snapshot even if the supervisor kills the process mid-test.
  class ExampleProgress
    attr_reader :ids

    def initialize(output, bail, failures_only)
      @ids = [] if failures_only
      @bail = bail
      @file = File.new("#{output}.active", "w", 0o600)
      @sequence = @completed = @duration_ms = 0
    end

    def summary = { completed: @completed, skipped: @ids.size - @completed, duration_ms: @duration_ms }

    def start(id, example)
      @sequence += 1
      write(id, example)
    end

    def finish(test, duration_ms)
      @ids << test[:id] if @ids
      unless %w[skipped excluded].include?(test[:status])
        @completed += 1
        @duration_ms += duration_ms
      end
      write(nil, bailed: @bail && test[:status] == "failed")
    end

    private

    def write(id, example = nil, bailed: false)
      snapshot = { sequence: @sequence, id:, completed: @completed, duration_ms: @duration_ms }
      snapshot[:bailed] = true if bailed
      if example
        snapshot[:example] = example
        snapshot[:started_ms] = ::Process.clock_gettime(::Process::CLOCK_MONOTONIC, :millisecond)
      end
      @file.pwrite("#{JSON.generate(snapshot)}\n", 0)
    end
  end

  # Runs one request, or forks a fresh child for each Linux preload job.
  class Runner
    include Preloader

    attr_reader :results

    def initialize(request)
      @request = request
      $stdout.sync = true if request["runner_log"]
      @results = []
      @completed = 0
      @progress = File.new(request["progress"], "w", 0o600) if request["progress"]
      @probes = ProbeTracker.new if request["track_probes"]
      @output = request.fetch("output")
      @root = Pathname.pwd
    end

    def run
      prepare_environment
      if (slots = @request["verify_database_slots"])
        require_relative "database_slots"
        endpoints = DatabaseSlots.plan(slots, @request.fetch("shared_read_only"), consumers: @request["consumer_slots"])
        return write(database_slots: endpoints)
      end

      load_runner
      # SimpleCov installs its RSpec around hook only when RSpec is already loaded.
      start_coverage(@request) if @request["coverage_dir"]
      guard_database
      @request["preload"] ? preload : execute
    rescue StandardError, ScriptError => e
      write(error: e.full_message)
      exit 1
    end

    def start_coverage(request)
      require "simplecov"
      SimpleCov.start do
        coverage_path request.fetch("coverage_dir")
        merging false
        parallel_tests false
        track_tests request.fetch("track_tests", true)
        enable_coverage :eval if request["rails"] && !request["cover_views"]
        cover_views if request["cover_views"]
        enable_coverage :branch if request["branches"]
        formats :json
        formatters [SimpleCov::Formatter::JSONFormatter, BranchFormatter] if request["branches"]
      end
    end

    def execute
      return if plugin_rejected?

      @attempt = ExampleProgress.new(@output, @request["bail"], @request["failures_only"]) if @request["active"]
      files = @request.fetch("files")
      raise "No test files" if files.empty?

      tests = @request.fetch("tests", [])
      locations = tests.empty? ? @request.fetch("locations", []).to_set : Set.new
      case @request["runner"]
      when "minitest"
        require_relative "minitest_adapter"
        MinitestAdapter.new(self).run(files, tests, locations, @request)
      when "rspec"
        run_rspec(files, tests, locations)
        finish(**RSpecAdapter.baseline_metadata(@request))
      end
    end

    def progress(selected = nil, result: nil)
      @last_test = yield if block_given? && (@progress || @request["compact"])
      return unless @progress

      @completed += 1 if result && result[:status] != "excluded"
      @selected = selected if selected
      # Overwrite one bounded line. Readers ignore any tail from a longer ID.
      @progress.pwrite("#{@completed} #{@selected} #{@last_test.to_s.byteslice(0, 512)}\n", 0)
    end

    def start_example
      id = yield if @request["example_timeout_ms"]
      @attempt&.start(id, @last_test) if id || @request["compact"]
      @probes&.start
      return if @captured_startup || !@request["coverage_dir"]

      BranchFormatter.new.startup
      @captured_startup = true
    end

    # Binary assertion diffs can contain bytes that scrub considers valid.
    def utf8_message(text) = text.encode("UTF-8", invalid: :replace, undef: :replace)

    def record(source, seconds, **test)
      duration_ms = (seconds * 1000).round
      @attempt&.finish(test, duration_ms)
      @probes&.finish(test.fetch(:id))
      progress(result: test) if @progress
      return if @attempt&.ids && test[:status] != "failed"

      file, line = source
      path = Pathname(file).expand_path.relative_path_from(@root).to_s
      test[:message] = utf8_message(test[:message]) if test[:message]
      @results << test.merge(file: path, line:, duration_ms:).compact
    end

    def finish(**extra)
      ids = @attempt&.ids || @results.map { |test| test[:id] }
      raise "No tests executed" if ids.empty?
      raise "Duplicate test IDs" if ids.uniq.size != ids.size

      check_selection(ids, @request.fetch("tests", []))
      @plugins&.after_run(@request, @results)
      write(**extra)
    end

    def failed? = @results.any? { |test| test[:status] == "failed" }

    def output_written? = @written

    def write(**extra)
      @plugins&.close
      extra[:error] = utf8_message(extra[:error]) if extra[:error]
      extra[:summary] = @attempt.summary if @attempt&.ids
      extra[:probes] = @probes.counts if @probes
      extra[:context_groups] = @context_groups if @context_groups
      File.write("#{@output}.tmp", JSON.generate(tests: @results, **extra))
      File.rename("#{@output}.tmp", @output)
      @written = true
    end

    private

    def prepare_environment
      ENV["RAILS_ENV"] = ENV["RACK_ENV"] = "test"
      ENV["MT_CPU"] = ENV["PARALLEL_WORKERS"] = "1"
      ENV["RMT_WORKER"] = @request.fetch("worker", 0).to_s
      $LOAD_PATH.unshift(*%w[lib test spec].map { |dir| File.expand_path(dir) })
    end

    def load_runner
      case @request.fetch("runner")
      when "minitest" then require "minitest"
      when "rspec" then require "rspec/core"
      else raise "Expected minitest or rspec"
      end
    end

    def run_rspec(files, tests, locations)
      require_relative "rspec_adapter"
      RSpec.configuration.dry_run = true if @request["dry_run"]
      adapter = RSpecAdapter.new(self, track_hooks: @request["track_probes"])
      adapter.fast_first(@request["fast_first"]) if @request["fast_first"]
      only = tests.to_set if @request["full_suite"]
      adapter.filter(@request.fetch("exclude_test", []), @request.fetch("exclude_tag", []), only)
      adapter.run(files, tests, @request["bail"], locations)
      @context_groups = adapter.context_groups if @probes
    end

    def plugin_rejected?
      return false if @request.fetch("plugins", []).empty?

      require_relative "plugins"
      @plugins = Plugins.new(@request["plugins"])
      if (reason = @plugins.check(@request))
        write(error: reason, compile_error: true)
        return true
      end
      @plugins.before_run(@request)
      false
    end

    def check_selection(ids, expected)
      return if expected.empty?

      extra = ids - expected
      raise "Unexpected tests: #{extra}" unless extra.empty?
      return if @request["bail"] && failed?

      missing = expected - ids
      raise "Missing tests: #{missing}" unless missing.empty?
    end

    def guard_database
      WorkerDatabase.install_for(@request) if @request["rails"]
    end
  end
end

if $PROGRAM_NAME == __FILE__
  RubyMutationTesting::Runner.new(RubyMutationTesting.parse_request(File.read(ARGV.shift))).run
end
