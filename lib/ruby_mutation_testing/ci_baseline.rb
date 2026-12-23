# frozen_string_literal: true

require "digest"
require "English"
require_relative "runner" unless defined?(RubyMutationTesting::Runner)

module RubyMutationTesting
  # Bind one worker's test evidence to its SimpleCov resultset.
  class CIBaseline
    def self.configured?
      SimpleCov.track_tests? && SimpleCov.branch_coverage? && SimpleCov.merging &&
        SimpleCov.parallel_tests == false && !SimpleCov.merge_subprocesses
    end

    def self.identity
      commit = `git rev-parse --verify HEAD`.strip
      inputs = %w[*.rb *.erb Gemfile* config/ :(exclude)vendor/bundle/]
      added = IO.popen(["git", "ls-files", "--others", "--exclude-standard", "--", *inputs], &:read)
      clean = $CHILD_STATUS.success? && added.empty? && system("git", "diff", "--quiet", "HEAD", "--")
      raise "Expected clean HEAD" unless clean && !commit.empty?

      prefix = ENV.key?("RMT_RUN_ID") ? "RMT" : "GITHUB"
      run_id, attempt = ENV.values_at("#{prefix}_RUN_ID", "#{prefix}_RUN_ATTEMPT")
      raise "Missing run ID or attempt" if run_id.to_s.empty? || attempt.to_s.empty?

      { commit:, run_id:, attempt: }
    end

    def self.runtime(rails: false, root: Dir.pwd)
      versions = [dependency, "simplecov", "rails"].map do |name|
        (Gem.loaded_specs[name] || Gem::Specification.find_all_by_name(name).max_by(&:version))&.version.to_s
      end
      files = %w[Gemfile Gemfile.lock gems.rb gems.locked .bundle/config .rspec .rspec-local .simplecov]
      config = files.to_h do |path|
        file = File.join(root, path)
        [path, (Digest::SHA256.file(file).hexdigest if File.file?(file))]
      end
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
      @owners = @path.join(".#{self.class.runner}-baseline.owners")
      @owners.open("a") { it.puts @pid }
      raise "Expected fresh coverage directory" if @resultset.exist? || !isolated?

      @metadata = self.class.identity.merge(command_name: SimpleCov.command_name, exclude_tag: tags,
                                            exclude_test: ids,)
      @formatter = BranchFormatter.new
    end

    def format(result)
      return unless isolated? && complete? && @metadata >= self.class.identity
      return unless result.command_name == @metadata[:command_name] && SimpleCov.coverage_path == @path.to_s

      digest = Digest::SHA256.file(@resultset).hexdigest
      receipt = @metadata.except(:exclude_tag, :exclude_test).merge(status: "passed", resultset_sha256: digest)
      self.class.write(@path.join("#{self.class.runner}-worker.json"), receipt)
      export(result, digest) if @startup
    rescue StandardError => e
      warn "Skipping #{self.class.runner} baseline export: #{e.message}"
    end

    private

    def export(result, resultset_sha256)
      tests, elapsed_ms = records
      return unless tests.uniq { it[:id] }.size == @count

      files = test_files.map { Pathname(it).expand_path.relative_path_from(Pathname.pwd).to_s }
      # Match the CLI's Rails detection independently of SimpleCov's template globs.
      rails = File.exist?("config/application.rb") || File.exist?("config/environment.rb")
      data = @metadata.merge(tests:, files:, resultset_sha256:, selection_guard: @selection_guard,
                             runtime: self.class.runtime(rails:), view_coverage: SimpleCov.view_coverage?,
                             startup: @startup, branches: @formatter.branches(result), elapsed_ms:,)
      self.class.write(@path.join("#{self.class.runner}-baseline.json"), data)
    end

    def isolated? = @owners.read == "#{@pid}\n"
  end
end

require_relative "ci_collation"
