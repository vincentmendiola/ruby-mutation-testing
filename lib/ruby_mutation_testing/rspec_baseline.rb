# frozen_string_literal: true

require_relative "ci_baseline"
require_relative "rspec_adapter"

module RubyMutationTesting
  # Observe ordinary RSpec jobs without filtering examples.
  class RSpecBaseline < CIBaseline
    def self.runner = "rspec"
    def self.dependency = "rspec-core"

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

    def initialize(tags, ids)
      super
      @tags = tags.map(&:to_sym)
    end

    def start(notification)
      @invalid = true if @count
      @count = notification.count
      @selection_guard = RSpecAdapter.selection_guard
    end

    def example_started(_notification)
      @invalid = true if @active
      @active = true
      @startup ||= @formatter.snapshot unless @snapshot_failed
    rescue StandardError
      @snapshot_failed = true
    end

    def example_finished(_notification)
      @active = false
    end

    def dump_summary(summary)
      @invalid = true if @summary
      @summary = summary
    end

    private

    def test_files = RSpec.configuration.files_to_run

    def complete?
      return false if @invalid || @active || !@summary || Process.pid != @pid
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
