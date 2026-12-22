# frozen_string_literal: true

require "open3"
require "tmpdir"

lib = File.expand_path("../lib", __dir__)
Dir.mktmpdir do |dir|
  Dir.chdir(dir) do
    File.write("case_test.rb", <<~TEST)
      require_relative "age"
      class AgeTest < Minitest::Test
        parallelize_me! if ENV["MODE"] == "parallel"
        if ENV["MODE"] == "custom"
          def self.methods_matching(pattern)
            raise "discovered twice" if @seen
            @seen = true
            super
          end
        end

        def test_age
          puts "called once"
          exit 42 if ENV["MODE"] == "interrupted"
          assert adult?(18) && ENV["MODE"] != "failed"
        end
      end
    TEST
    File.write("age.rb", "def adult?(age) = age >= 18\n")
    File.write("run.rb", <<~RUN)
      require "minitest/autorun"
      require "simplecov"
      SimpleCov.start do
        command_name "mini"
        coverage_dir ENV.fetch("MODE")
        merging true
        parallel_tests false
        track_tests
        enable_coverage :branch
        formats :json
      end
      require "ruby_mutation_testing/minitest_baseline"
      files = ["case_test.rb"]
      files << "missing_test.rb" if ENV["MODE"] == "missing"
      RubyMutationTesting::MinitestBaseline.install(files:)
      require_relative "case_test"
    RUN
    system("git", "init", "-q", exception: true)
    system("git", "add", ".", exception: true)
    system("git", "-c", "user.name=Test", "-c", "user.email=test@example.org", "-c", "commit.gpgsign=false",
           "commit", "-qm", "test: define serial suite", exception: true,)

    env = { "RMT_RUN_ID" => "123", "RMT_RUN_ATTEMPT" => "1", "MT_CPU" => "2" }
    %w[serial failed interrupted parallel filtered missing custom].each do |mode|
      args = mode == "filtered" ? %w[--name test_age] : []
      log, status = Open3.capture2e(env.merge("MODE" => mode), RbConfig.ruby, "-I", lib, "run.rb", *args)
      raise "#{mode}: #{log}" unless status.exitstatus == { "failed" => 1, "interrupted" => 42 }.fetch(mode, 0)
      raise "#{mode}: #{log}" unless log.scan("called once").size == 1

      %w[worker baseline].each do |kind|
        raise "#{mode} #{kind}: #{log}" unless File.exist?("#{mode}/minitest-#{kind}.json") == (mode == "serial")
      end
    end
  end
end
