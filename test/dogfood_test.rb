# frozen_string_literal: true

require "minitest/autorun"
require "tmpdir"
require_relative "../lib/ruby_mutation_testing"
require_relative "../lib/ruby_mutation_testing/plugins"

# Exercise the public extension API from a copy of our own Ruby library.
class DogfoodTest < Minitest::Test
  Handler = Struct.new(:reason, :events) do
    def check(*) = reason
    def ignore(*) = reason
    def close = events << reason
  end

  def setup
    @events = []
    @plugins = RubyMutationTesting::Plugins.new([])
    add("first")
  end

  def add(name, value = name, replace: false)
    @plugins.register(name, Handler.new(value, @events), replace:)
  end

  def test_validates_registration
    assert_equal "Expected plugin name", assert_raises(ArgumentError) { add(" ") }.message
    assert_raises(ArgumentError) { add(1) }
    assert_equal "Duplicate plugin first", assert_raises(ArgumentError) { add("first") }.message
    error = assert_raises(ArgumentError) { @plugins.register("none", Object.new, replace: false) }
    assert_equal "No supported hooks for none", error.message
  end

  def test_checker_runs_only_for_mutants
    assert_nil @plugins.check({})
    assert_equal "first", @plugins.check("active" => "0")
    assert_equal "first", @plugins.check("mutant" => {})
  end

  def test_rejects_empty_and_non_string_reasons
    [" ", 1].each do |value|
      add("first", value, replace: true)
      error = assert_raises(TypeError) { @plugins.check("active" => "1") }
      assert_equal "first.check must return nil or a nonempty reason", error.message
    end
  end

  def test_keeps_explicit_ignores_and_uses_the_first_reason
    add("second")
    assert_equal [nil, "first"], @plugins.ignore("price.rb", "3", [{ "ignored" => "directive" }, {}])
  end

  def test_replacement_and_cleanup
    add("second")
    add("first", "replacement", replace: true)
    assert_equal ["first"], @events
    @plugins.close
    @plugins.close
    assert_equal %w[first replacement second], @events
  end

  def test_only_expected_frameworks_are_accepted
    %w[rspec minitest].each { @plugins.before_run("runner" => it) }
    error = assert_raises(RuntimeError) { @plugins.before_run("runner" => "unknown") }
    assert_equal "Expected minitest or rspec", error.message
  end
end

# Exercise the real file loader, including its cleanup path after partial registration.
class PluginLoaderTest < Minitest::Test
  def test_registration_requires_a_loader
    error = assert_raises(RuntimeError) { RubyMutationTesting.register("bad", Object.new) }
    assert_equal "Registration outside plugin loading", error.message
  end

  def test_plugin_files_reject_duplicate_registration_by_default
    Dir.mktmpdir do |dir|
      source = 'RubyMutationTesting.register("same", Struct.new(:check).new)'
      %w[one two].each { |name| File.write(File.join(dir, "#{name}.rb"), source) }

      error = assert_raises(ArgumentError) { RubyMutationTesting::Plugins.new([dir]) }
      assert_equal "Duplicate plugin same", error.message
    end
  end

  def test_rejects_empty_plugin_directory
    Dir.mktmpdir do |dir|
      error = assert_raises(RuntimeError) { RubyMutationTesting::Plugins.new([dir]) }
      assert_equal "No Ruby plugins in #{dir}", error.message
    end
  end

  def test_loads_directory_and_unwinds_on_failure
    Dir.mktmpdir do |dir|
      path = File.join(dir, "one.rb")
      File.write(path, <<~SOURCE)
        RubyMutationTesting::Plugins.new([])
        class DogfoodExtension
          def check(*) = "loaded"
          def close = File.write(File.join(__dir__, "closed"), "yes")
        end
        RubyMutationTesting.register("one", DogfoodExtension.new)
      SOURCE
      loaded = RubyMutationTesting::Plugins.new([path])
      refute Object.const_defined?(:DogfoodExtension, false)
      assert_equal "loaded", loaded.check("active" => "1")
      refute File.exist?(File.join(dir, "closed"))
      bad = File.join(dir, "two.rb")
      File.write(bad, "# no registration")
      error = assert_raises(RuntimeError) { RubyMutationTesting::Plugins.new([dir]) }
      assert_equal "No extension registered in #{bad}", error.message
      assert_equal "yes", File.read(File.join(dir, "closed"))
      loaded.close
    end
  end
end

# Verify ordered callbacks, optional hooks and cleanup after a failure.
class PluginLifecycleTest < Minitest::Test
  Listener = Struct.new(:name, :events) do
    def before_run(request) = events << [name, request]
    def after_run(request, results) = events << [name, request, results]
    def report(result) = events << [name, result]

    def close
      events << name
      raise name
    end
  end

  def setup
    @plugins = RubyMutationTesting::Plugins.new([])
    @events = []
    %w[one two].each { |name| @plugins.register(name, Listener.new(name, @events), replace: false) }
  end

  def test_forwards_hooks_in_order
    request = { "runner" => "rspec" }
    @plugins.before_run(request)
    @plugins.after_run(request, [:passed])
    assert_nil @plugins.report(:finished)
    assert_equal [
      ["one", request], ["two", request],
      ["two", request, [:passed]], ["one", request, [:passed]],
      ["one", :finished], ["two", :finished],
    ], @events
  end

  def test_optional_lifecycle_hooks_can_be_absent
    plugins = RubyMutationTesting::Plugins.new([])
    plugins.register("check_only", Struct.new(:check).new, replace: false)
    plugins.after_run({}, [])
    assert_nil plugins.report(:finished)
    plugins.close
  end

  def test_cleanup_continues_and_raises_first_failure
    error = assert_raises(RuntimeError) { @plugins.close }
    assert_equal "two", error.message
    @plugins.close
    assert_equal %w[two one], @events
  end

  def test_skips_unsupported_hooks_and_nil_reasons
    @plugins.register("noop", Struct.new(:check).new, replace: false)
    @plugins.register("noop", Struct.new(:report).new, replace: true)
    @plugins.register("quiet", DogfoodTest::Handler.new(nil, @events), replace: false)
    assert_nil @plugins.check("active" => "1")
    @plugins.register("last", DogfoodTest::Handler.new("stop", @events), replace: false)
    assert_equal "stop", @plugins.check("active" => "1")
  end
end

# Stub only the launcher's Process constant so no nested mutation run starts.
class LauncherTest < Minitest::Test
  Status = Struct.new(:exitstatus, :termsig)
  Child = Struct.new(:status, :arguments, :waited) do
    def exec(*args)
      self.arguments = args
      raise Errno::ENOENT
    end

    def spawn(*args)
      self.arguments = args
      123
    end

    def wait2(pid)
      self.waited = pid
      [pid, status]
    end
  end

  def setup
    @child = Child.new
    RubyMutationTesting.const_set(:Process, @child)
  end

  def teardown
    RubyMutationTesting.send(:remove_const, :Process)
  end

  def test_forwards_arguments_and_returns_status
    @child.status = Status.new(2)
    assert_equal 2, RubyMutationTesting.run("run", "path with spaces")
    binary = RubyMutationTesting::BINARY
    assert_equal [{ "RMT_LIB" => RubyMutationTesting::LIB }, [binary, binary], "run", "path with spaces"],
                 @child.arguments
    assert_equal 123, @child.waited
  end

  def test_missing_native_engine
    _, error = capture_io { assert_equal 2, RubyMutationTesting.run("--version", replace: true) }
    assert_includes error, "native gem"
    assert_includes error, "force_ruby_platform"
    binary = RubyMutationTesting::BINARY
    assert_equal [{ "RMT_LIB" => RubyMutationTesting::LIB }, [binary, binary], "--version"], @child.arguments
    assert_nil @child.waited
  end

  def test_returns_signal_status
    @child.status = Status.new(nil, 15)
    assert_equal 143, RubyMutationTesting.run
  end
end
