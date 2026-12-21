# frozen_string_literal: true

require "minitest/autorun"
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
    assert_raises(ArgumentError) { add(" ") }
    assert_raises(ArgumentError) { add(1) }
    assert_raises(ArgumentError) { add("first") }
    assert_raises(ArgumentError) { @plugins.register("none", Object.new, replace: false) }
  end

  def test_checker_runs_only_for_mutants
    assert_nil @plugins.check({})
    assert_equal "first", @plugins.check("active" => "0")
    assert_equal "first", @plugins.check("mutant" => {})
    add("first", " ", replace: true)
    assert_raises(TypeError) { @plugins.check("active" => "1") }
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
    assert_raises(RuntimeError) { @plugins.before_run("runner" => "unknown") }
  end
end
