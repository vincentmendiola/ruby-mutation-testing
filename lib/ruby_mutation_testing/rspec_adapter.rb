# frozen_string_literal: true

module RubyMutationTesting
  # Uses scoped example IDs for execution and definition locations for coverage.
  class RSpecAdapter
    def initialize(runner)
      @runner = runner
    end

    def run(files, tests, bail, locations)
      RSpec.configuration.reporter.register_listener(self, :example_started, :example_finished)
      unless locations.empty?
        RSpec.configuration.filter_run_excluding(location: ->(site) { !locations.include?(site.delete_prefix("./")) })
      end
      paths = tests.empty? ? files : tests.map { |id| id.delete_prefix("rspec:") }
      code = RSpec::Core::Runner.run([bail ? "--fail-fast" : "--no-fail-fast", *paths])
      raise "RSpec failed outside an example" if RSpec.world.non_example_failure || (code != 0 && !@runner.failed?)
    end

    def example_started(*) = @runner.capture_startup

    def example_finished(notification)
      example = notification.example
      result = example.execution_result
      status = result.status == :pending ? "skipped" : result.status.to_s
      @runner.record(
        example.metadata.values_at(:file_path, :line_number), result.run_time,
        id: "rspec:#{example.id.delete_prefix("./")}", name: example.full_description,
        status:, message: result.exception&.message || result.pending_message,
      )
    end
  end
end
