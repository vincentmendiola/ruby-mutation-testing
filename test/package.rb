# frozen_string_literal: true

require "tmpdir"
require "fileutils"
require "json"
require "json_schemer"
require "net/http"
require "open3"

def install_project(dir, gemfile)
  ENV["GEM_PATH"] = Gem.path.join(File::PATH_SEPARATOR)
  ENV["GEM_HOME"] = File.join(dir, ".gems")
  ENV["PATH"] = "#{File.dirname(RbConfig.ruby)}:#{ENV.fetch("PATH")}"
  FileUtils.mkdir_p(%w[vendor/cache test spec lib])
  FileUtils.cp(gemfile, "vendor/cache")
  File.write("Gemfile", <<~GEMFILE)
    source "https://rubygems.org"
    gem "ruby-mutation-testing"
    gem "rake"
    gem "minitest"
    gem "rspec-core"
    gem "rspec-expectations"
    gem "railties", "~> 8.1.0"
  GEMFILE
  File.write("Rakefile", 'require "ruby_mutation_testing/tasks"')
  File.write("lib/subject.rb", <<~CODE)
    class Price
      def self.double(value)
        value * 2
      end
    end
  CODE
  File.write("test/test_subject.rb", <<~CODE)
    require "minitest/autorun"
    require_relative "../lib/subject"
    class PriceTest < Minitest::Test
      def test_double
        assert_equal 10, Price.double(5)
      end
    end
  CODE
  File.write("spec/subject_spec.rb", <<~CODE)
    require_relative "../lib/subject"
    RSpec.describe Price do
      it("doubles") { expect(Price.double(5)).to eq(10) }
    end
  CODE

  system("bundle", "install", "--local", "--no-cache", exception: true)
end

def verify_installation(gemfile, spec)
  verify = <<~RUBY
    installed = Gem.loaded_specs.fetch("ruby-mutation-testing").cache_file
    abort "Installed a different gem" unless FileUtils.compare_file(ARGV.first, installed)
  RUBY
  system("bundle", "exec", "ruby", "-rfileutils", "-e", verify, gemfile, exception: true)
  version, status = Open3.capture2("bundle", "exec", spec.name, "--version")
  abort "Unexpected CLI version" unless status.success? && version.strip == "#{spec.name} #{spec.version}"
end

def run_standalone
  File.rename("Gemfile", "Gemfile.saved")
  system(File.join(ENV.fetch("GEM_HOME"), "bin", "ruby-mutation-testing"), "run",
         "--runner", "minitest", "--mutate", "lib/subject.rb", "--tests", "test/test_subject.rb",
         "--static", "ignore", "--reporters", "json", exception: true,)
  File.rename("Gemfile.saved", "Gemfile")
end

def cache_dependency(name)
  spec = Gem::Specification.find_by_name(name)
  return FileUtils.cp(spec.cache_file, "vendor/cache") if File.file?(spec.cache_file)

  # Docker's Ruby includes default gems but prunes their cached archives.
  Dir.chdir("vendor/cache") do
    system("gem", "fetch", name, "--version", spec.version.to_s, exception: true)
  end
end

def run_vendored
  File.write("Gemfile", <<~GEMFILE)
    source "https://rubygems.org"
    gem "ruby-mutation-testing"
    gem "minitest"
  GEMFILE
  %w[minitest drb prism simplecov].each { cache_dependency(it) }
  FileUtils.rm_f("config/environment.rb")
  File.write("test/test_subject.rb", <<~CODE)
    require "minitest/autorun"
    require_relative "../lib/subject"
    class VendorTest < Minitest::Test
      def test_double
        assert_equal ENV.fetch("EXPECTED_PATH"), Bundler.bundle_path.dirname.dirname.to_s
        assert_equal 10, Price.double(5)
      end
    end
  CODE
  ENV["EXPECTED_PATH"] = File.join(File.realpath("."), "vendor/bundle")
  ENV["BUNDLE_APP_CONFIG"] = ".bundle"
  system("bundle", "config", "set", "--local", "path", "vendor/bundle", exception: true)
  system("bundle", "install", "--local", exception: true)
  system(File.join(ENV.fetch("GEM_HOME"), "bin", "ruby-mutation-testing"), "run", "--runner", "minitest",
         "--mutate", "lib/subject.rb", "--tests", "test/test_subject.rb",
         "--static", "ignore", "--reporters", "json", exception: true,)
end

schema = if ENV["RMT_REPORT_SCHEMA"]
           File.read(ENV.fetch("RMT_REPORT_SCHEMA"))
         else
           Net::HTTP.get(URI("https://raw.githubusercontent.com/stryker-mutator/mutation-testing-elements/d6e7a6cf1533dbc62dacc347e5fab028d8849be1/packages/report-schema/src/mutation-testing-report-schema.json"))
         end
validator = JSONSchemer.schema(JSON.parse(schema))

spec = Gem::Specification.load("ruby-mutation-testing.gemspec")
gemfile = File.realpath("pkg/#{spec.file_name}")
Dir.mktmpdir("rmt-consumer") do |dir|
  Dir.mkdir(File.join(dir, "project"))
  Dir.chdir(File.join(dir, "project")) do
    install_project(dir, gemfile)
    verify_installation(gemfile, spec)
    run_standalone
    system("bundle", "exec", "ruby", "-rruby_mutation_testing", "-e",
           'exit RubyMutationTesting.run("--version")', exception: true,)
    system("bundle", "exec", "rake", "mutation:run[--help]", exception: true)

    [false, true].each do |rails|
      target = rails ? "app/views/price.html.erb" : "lib/subject.rb"
      if rails
        FileUtils.mkdir_p("app/views")
        File.write(target, "<%= Price.double(5) %>")
        Dir.mkdir("config")
        File.write("config/environment.rb", <<~CODE)
          require "rails"
          require "action_controller/railtie"
          require "action_view/railtie"
          class Store < Rails::Application
            config.eager_load = false
            config.root = Dir.pwd
          end
          Store.initialize!
        CODE
        %w[test/test_subject.rb spec/subject_spec.rb].each do |path|
          source = File.read(path).sub("Price.double(5)", 'ActionController::Base.render(template: "price").to_i')
          File.write(path, "require_relative \"../config/environment\"\n#{source}")
        end
      end
      { "minitest" => "test/test_subject.rb", "rspec" => "spec/subject_spec.rb" }.each do |runner, test|
        report = "reports/mutation/mutation.json"
        FileUtils.rm_f(report)
        system("bundle", "exec", "ruby-mutation-testing", "run", "--runner", runner,
               "--coverage", rails ? "off" : "per-test", "--static", "ignore", "--mutate", target,
               "--tests", test, "--reporters", "json", exception: true,)
        result = JSON.parse(File.read(report))
        errors = validator.validate(result).map { it.fetch("error") }
        abort errors.join("\n") unless errors.empty?
        mutants = result.fetch("files").fetch(target).fetch("mutants")
        abort "Expected a kill" unless mutants.any? { |m| m.fetch("status") == "Killed" }
      end
    end
    run_vendored
  end
end
