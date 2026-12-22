# frozen_string_literal: true

require "open3"
require "tmpdir"

def verify_native(spec)
  host = spec.platform.to_s
  system("bundle", "lock", "--add-platform", "x86_64-darwin", host, "--local", exception: true)
  system("bundle", "install", "--local", "--no-cache", exception: true)
  version, status = Open3.capture2("bundle", "exec", spec.name, "--version")
  abort "Unexpected CLI version: #{version}" unless status.success? && version.strip == "#{spec.name} #{spec.version}"

  verify_lock(spec, host)
end

def verify_lock(spec, host)
  lock = File.read("Gemfile.lock")
  platforms = lock.split("PLATFORMS\n").last.split("\n\n").first.split
  abort lock unless ([host, "x86_64-darwin"] - platforms).empty?
  [spec.version, "#{spec.version}-#{spec.platform}"].each do |version_id|
    abort lock unless lock.include?("    #{spec.name} (#{version_id})\n")
  end
end

def verify_portable(spec)
  ENV["BUNDLE_FORCE_RUBY_PLATFORM"] = "true"
  system("bundle", "install", "--local", "--no-cache", exception: true)
  system("bundle", "exec", "ruby", "-rruby_mutation_testing/rspec_baseline", "-e",
         'abort unless Gem.loaded_specs.fetch("ruby-mutation-testing").platform == "ruby"', exception: true,)
  api = ["ruby", "-rruby_mutation_testing", "-e", 'exit RubyMutationTesting.run("--version")']
  [[spec.name, "--version"], api].each do |command|
    _, error, status = Open3.capture3("bundle", "exec", *command)
    abort "#{command} failed unexpectedly: #{error}" unless status.exitstatus == 2 && error.match?(/native/i)
  end
end

spec = Gem::Specification.load("ruby-mutation-testing.gemspec")
packages = [spec.file_name, "#{spec.name}-#{spec.version}.gem"].map { File.realpath("pkg/#{it}") }
ENV["GEM_PATH"] = Gem.path.join(File::PATH_SEPARATOR)
ENV["PATH"] = "#{File.dirname(RbConfig.ruby)}:#{ENV.fetch("PATH")}"
[false, true].each do |portable|
  Dir.mktmpdir("rmt-consumer") do |dir|
    Dir.chdir(dir) do
      ENV["GEM_HOME"] = File.join(dir, ".gems")
      ENV["HOME"] = dir
      system("gem", "install", "--local", "--no-document", *packages, exception: true)
      File.write("Gemfile", <<~GEMFILE)
        source "https://rubygems.org"
        gem "#{spec.name}", "= #{spec.version}"
      GEMFILE
      portable ? verify_portable(spec) : verify_native(spec)
    end
  end
end
