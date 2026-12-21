# frozen_string_literal: true

module RubyMutationTesting
  class RSpecAdapter
    def initialize(runner)
      @runner = runner
    end

    def run(files, tests, bail, locations)
      RSpec.configuration.reporter.register_listener(self, :example_finished)
      unless locations.empty?
        RSpec.configuration.filter_run_excluding(location: ->(site) { !locations.include?(site.delete_prefix("./")) })
      end
      paths = tests.empty? ? files : tests.map { |id| id.delete_prefix("rspec:") }
      code = RSpec::Core::Runner.run([bail ? "--fail-fast" : "--no-fail-fast", *paths])
      raise "RSpec failed outside an example" if RSpec.world.non_example_failure || (code != 0 && !@runner.failed?)
    end

    def example_finished(notification)
      example = notification.example
      result = example.execution_result
      status = result.status == :pending ? "skipped" : result.status.to_s
      @runner.record("rspec:#{example.id.delete_prefix('./')}", example.full_description,
                     example.metadata[:file_path], example.metadata[:line_number], status,
                     result.run_time, result.exception&.message || result.pending_message)
    end
  end
end
