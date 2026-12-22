# frozen_string_literal: true

module RubyMutationTesting
  # Uses scoped example IDs for execution and definition locations for coverage.
  class RSpecAdapter
    # RSpec's public :message event mixes arbitrary user messages with formatted
    # failures (including source). Capture only the exception before formatting.
    module SuiteFailure
      attr_reader :suite_failure

      def notify_non_example_exception(exception, *)
        @suite_failure ||= exception
        super
      end
    end

    # RSpec excludes SystemExit from its suite hook exception handler.
    module SuiteExit
      private

      def run_suite_hooks(description, ...)
        super
      rescue SystemExit => e
        reporter.notify_non_example_exception(e, description)
        raise
      end
    end

    def self.baseline_metadata(request)
      return {} unless request["config_root"]

      require_relative "rspec_baseline"
      { baseline_runtime: RSpecBaseline.runtime(rails: request["rails"], root: request.fetch("config_root")),
        selection_guard: (selection_guard if request["locations"]), }
    end

    # A filtered run can change which suite and group setup runs. An unknown
    # RSpec API makes the export ineligible for narrowing, even on older gems.
    def self.selection_guard
      config = RSpec.configuration
      hooks = %i[@before_suite_hooks @after_suite_hooks]
      return "suite-hooks" unless hooks.all? { config.instance_variable_get(it)&.empty? }

      groups = RSpec.world.example_groups.flat_map(&:descendants)
      return "order" unless defined_order?(config.ordering_registry, groups)
      return "context-hooks" if context_hooks?(config) || groups.any? { context_hooks?(it) }

      "defined"
    rescue StandardError
      "unknown"
    end

    def self.defined_order?(registry, groups)
      order = registry.fetch(:defined)
      order.instance_of?(RSpec::Core::Ordering::Identity) && registry.fetch(:global).equal?(order) &&
        groups.all? { it.ordering_strategy.equal?(order) }
    end

    def initialize(runner, track_hooks: false)
      @runner = runner
      @singleton_groups = {} if track_hooks
      RSpec.configuration.singleton_class.prepend(SuiteExit)
      @root = "#{Dir.pwd}/"
    end

    def self.excluded?(example, id, ids, tags)
      ids.include?(id) || tags.any? { example.metadata[it] }
    end

    # RSpec resolves run_all_when_everything_filtered in announce_filters.
    # Narrow its final selection before counting examples or running group hooks.
    def filter(ids, tags, only)
      return if !only && (ids + tags).empty?

      @load_files = !only.nil?
      @excluded = {}
      tags = tags.map(&:to_sym)
      reject_examples do |example|
        id = "rspec:#{example.id.delete_prefix("./")}"
        next true if only && !only.include?(id)

        @excluded[id] = example if RSpecAdapter.excluded?(example, id, ids, tags)
      end
    end

    def reject_examples(&)
      RSpec.world.define_singleton_method(:announce_filters) do
        super()
        filtered_examples.each_value { |examples| examples.reject!(&) }
      end
    end

    # Register before Runner.run so options and spec helpers still take precedence.
    def fast_first(durations)
      registry = RSpec.configuration.ordering_registry
      return unless registry.fetch(:global).equal?(registry.fetch(:defined))

      RSpec.configuration.register_ordering(:global) do |items|
        items.sort_by.with_index do |item, index|
          examples = item.is_a?(Class) ? item.descendant_filtered_examples : [item]
          fastest = examples.filter_map { |example| durations["rspec:#{example.id.delete_prefix("./")}"] }.min
          [fastest || Float::INFINITY, index]
        end
      end
    end

    # Dropping a group's last example also drops its context hooks. Keep the
    # innermost such group for each example, or every group on an unknown API.
    def context_groups
      groups = {}
      RSpec.world.example_groups.flat_map(&:descendants).each do |group|
        next unless RSpecAdapter.context_hooks?(group)

        group.descendant_filtered_examples.each do |example|
          groups["rspec:#{example.id.delete_prefix("./")}"] = group.id
        end
      end
      groups.merge!(@singleton_groups)
    end

    def self.context_hooks?(group)
      hooks = group.hooks
      !hooks.respond_to?(:all_hooks_for, true) ||
        %i[before after].any? { hooks.send(:all_hooks_for, it, :context).any? }
    end

    def spec_paths(files, tests)
      return files if tests.empty?

      ids = tests.map { |id| id.delete_prefix("rspec:") }
      @load_files ? files + ids : ids
    end

    def run(files, tests, bail, locations)
      reporter = RSpec.configuration.reporter.extend(SuiteFailure)
      reporter.register_listener(self, :start, :example_started, :example_finished)
      unless locations.empty?
        RSpec.configuration.filter_run_excluding(location: ->(site) { !locations.include?(site.delete_prefix("./")) })
      end
      paths = spec_paths(files, tests)
      code = run_specs(reporter, [bail ? "--fail-fast" : "--no-fail-fast", *paths])
      record_exclusions
      raise_suite_failure(reporter.suite_failure)
      raise "RSpec failed outside an example" if RSpec.world.non_example_failure || (code != 0 && !@runner.failed?)
    end

    def record_exclusions
      @excluded&.each do |id, example|
        @runner.record(example.metadata.values_at(:file_path, :line_number), 0,
                       id:, name: example.full_description, status: "excluded",)
      end
    end

    def run_specs(reporter, args)
      RSpec::Core::Runner.run(args)
    rescue StandardError, ScriptError, SystemExit
      # A formatter can fail while reporting an earlier suite exception.
      raise_suite_failure(reporter.suite_failure)
      raise
    end

    def raise_suite_failure(error)
      return unless error

      frame = error.backtrace_locations&.find do |location|
        path = location.absolute_path
        path&.start_with?(@root) && !path.start_with?("#{@root}vendor/bundle/")
      end
      site = "#{frame.absolute_path.delete_prefix(@root)}:#{frame.lineno}" if frame
      diagnostic = [site, error.class.to_s, error.message].compact.map { diagnostic_text(it) }.join(": ")
      @runner.write(error: "RSpec failed outside an example", diagnostic:)
      exit 1
    end

    def diagnostic_text(text)
      @runner.utf8_message(text).gsub(/[[:cntrl:]\p{Zl}\p{Zp}]/) { it.dump[1...-1] }
    end

    def start(notification)
      # A matched but deliberately excluded selection is valid. RSpec checks
      # this setting after the start event, before executing the examples.
      count = notification.count
      RSpec.configuration.fail_if_no_examples = false if count.zero? && @excluded&.any?
      @runner.progress(count)
    end

    def example_started(notification)
      example = notification.example
      # RSpec installs metadata-filtered context hooks on the example instance.
      instance = example.example_group_instance if @singleton_groups
      if instance && RSpecAdapter.context_hooks?(instance.singleton_class)
        id = "rspec:#{example.id.delete_prefix("./")}"
        @singleton_groups[id] = id
      end
      @runner.progress { "rspec:#{example.id.delete_prefix("./")}" }
      @runner.start_example { "rspec:#{example.id.delete_prefix("./")}" }
    end

    def example_finished(notification)
      RSpecAdapter.record(@runner, notification.example)
    end

    def self.record(runner, example)
      result = example.execution_result
      status = result.status == :pending ? "skipped" : result.status.to_s
      runner.record(
        example.metadata.values_at(:file_path, :line_number), result.run_time,
        id: "rspec:#{example.id.delete_prefix("./")}", name: example.full_description,
        status:, message: result.exception&.message || result.pending_message,
      )
    end
  end
end
