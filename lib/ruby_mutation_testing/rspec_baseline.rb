# frozen_string_literal: true

require "digest"
require_relative "runner" unless defined?(RubyMutationTesting::Runner)
require_relative "rspec_adapter"

module RubyMutationTesting
  # Listen to normal CI runs without filtering examples or replacing formatters.
  class RSpecBaseline
    def self.configured?
      SimpleCov.track_tests? && SimpleCov.branch_coverage? && SimpleCov.merging &&
        SimpleCov.parallel_tests == false && !SimpleCov.merge_subprocesses
    end

    def self.install(exclude_tag: [], exclude_test: [])
      return if ENV.key?("RMT_WORKER") || RSpec.configuration.dry_run
      return unless configured?

      listener = new(exclude_tag.map(&:to_s).sort, exclude_test.map(&:to_s).sort)
      RSpec.configuration.reporter.register_listener(listener, :start, :example_started, :example_finished,
                                                     :dump_summary,)
      SimpleCov.formatters [*SimpleCov.formatters, listener]
    rescue StandardError => e
      warn "Skipping RSpec baseline installation: #{e.message}"
    end

    def self.identity
      commit = `git rev-parse --verify HEAD`.strip
      raise "Expected clean HEAD" unless !commit.empty? && system("git", "diff", "--quiet", "HEAD", "--")

      prefix = ENV.key?("RMT_RUN_ID") ? "RMT" : "GITHUB"
      run_id, attempt = ENV.values_at("#{prefix}_RUN_ID", "#{prefix}_RUN_ATTEMPT")
      raise "Missing run ID or attempt" if run_id.to_s.empty? || attempt.to_s.empty?

      { commit:, run_id:, attempt: }
    end

    def self.runtime(rails: false)
      versions = %w[rspec-core simplecov rails].map do |name|
        (Gem.loaded_specs[name] || Gem::Specification.find_all_by_name(name).max_by(&:version))&.version.to_s
      end
      files = %w[Gemfile Gemfile.lock gems.rb gems.locked .bundle/config .rspec .rspec-local .simplecov]
      config = files.to_h { |path| [path, (Digest::SHA256.file(path).hexdigest if File.file?(path))] }
      env = ENV.values_at("RUBYOPT", "RUBYLIB", "BUNDLE_WITHOUT", "RMT_BASELINE_CONFIG")
      env.concat(%w[RAILS_ENV RACK_ENV].map { ENV.fetch(it, "test") })
      Digest::SHA256.hexdigest(JSON.generate([1, rails, RUBY_DESCRIPTION, Digest::SHA256.file(RbConfig.ruby).hexdigest,
                                              versions, config, env,]))
    end

    def self.write(path, data)
      payload = JSON.generate(data)
      File.write(path, JSON.generate(sha256: Digest::SHA256.hexdigest(payload), payload:))
    end

    def initialize(tags, ids)
      @pid = Process.pid
      @path = Pathname(SimpleCov.coverage_path)
      @resultset = @path.join(".resultset.json")
      # Every contender leaves a mark so even the first writer detects overlap.
      @path.mkpath
      @owners = @path.join(".rspec-baseline.owners")
      @owners.open("a") { it.puts @pid }
      raise "Expected fresh coverage directory" if @resultset.exist? || !isolated?

      @metadata = RSpecBaseline.identity.merge(command_name: SimpleCov.command_name, exclude_tag: tags,
                                               exclude_test: ids,)
      @tags = tags.map(&:to_sym)
      @formatter = BranchFormatter.new
    end

    def start(notification)
      @invalid = true if @count
      @count = notification.count
    end

    def example_started(_notification)
      @invalid = true if @active
      @active = true
      @startup ||= @formatter.snapshot
    rescue StandardError
      @invalid = true
    end

    def example_finished(_notification)
      @active = false
    end

    def dump_summary(summary)
      @invalid = true if @summary
      @summary = summary
    end

    def format(result)
      return unless isolated? && complete? && @metadata >= RSpecBaseline.identity
      return unless result.command_name == @metadata[:command_name] && SimpleCov.coverage_path == @path.to_s

      tests, elapsed_ms = records
      return unless tests.uniq { it[:id] }.size == @count

      data = @metadata.merge(tests:, runtime: RSpecBaseline.runtime(rails: SimpleCov.view_coverage?), startup: @startup,
                             branches: @formatter.branches(result), elapsed_ms:,
                             resultset_sha256: Digest::SHA256.file(@resultset).hexdigest,)
      RSpecBaseline.write(@path.join("rspec-baseline.json"), data)
    rescue StandardError => e
      warn "Skipping RSpec baseline export: #{e.message}"
    end

    private

    def isolated? = @owners.read == "#{@pid}\n"

    def complete?
      return false if @invalid || @active || !@startup || !@summary || Process.pid != @pid
      return false if RSpec.configuration.dry_run || RSpec.world.non_example_failure

      successful?
    end

    def successful?
      @summary.examples.size == @count && @summary.failed_examples.empty? &&
        @summary.errors_outside_of_examples_count.zero?
    end

    def records
      elapsed = @summary.load_time + @summary.duration
      runner = Runner.new("output" => nil)
      @summary.examples.each do |example|
        id = "rspec:#{example.id.delete_prefix("./")}"
        if RSpecAdapter.excluded?(example, id, @metadata[:exclude_test], @tags)
          elapsed -= example.execution_result.run_time
          runner.record(example.metadata.values_at(:file_path, :line_number), 0,
                        id:, name: example.full_description, status: "excluded",)
        else
          RSpecAdapter.record(runner, example)
        end
      end
      [runner.results, (elapsed * 1000).round]
    end
  end
end

require_relative "rspec_collation"
