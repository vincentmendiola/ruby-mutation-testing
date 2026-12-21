# frozen_string_literal: true

require "rake"
require_relative "../ruby_mutation_testing"

namespace :mutation do
  %w[init discover run].each do |command|
    desc "Invoke ruby-mutation-testing #{command}"
    task command do |_, args|
      code = RubyMutationTesting.run(command, *args.extras)
      exit code unless code.zero?
    end
  end
end
