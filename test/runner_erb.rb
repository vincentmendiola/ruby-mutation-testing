# frozen_string_literal: true

require "fileutils"
require "json"
require "open3"
require "tmpdir"

CLI = ENV.fetch("RMT_CLI") { File.expand_path("../target/debug/ruby-mutation-testing", __dir__) }
PARTIAL = "app/views/users/_age.html.erb"
SOURCE = "<%= enabled ? age >= 18 : age <= 7 %>"

def write_app
  FileUtils.mkdir_p(%w[config test spec app/views/users])
  File.write(PARTIAL, SOURCE)
  File.write("config/environment.rb", <<~APP)
    require "rails"
    require "action_controller/railtie"
    require "action_view/railtie"
    class Shop < Rails::Application
      config.root = Dir.pwd
      config.eager_load = false
      config.action_view.cache_template_loading = true
    end
    Shop.initialize!
    def render_age
      ActionController::Base.render(partial: "users/age", locals: { enabled: true, age: 18 })
    end
  APP
  File.write("test/age_test.rb", <<~MINI)
    require_relative "../config/environment"
    require "rails/test_help"
    class AgeTest < ActiveSupport::TestCase
      def test_render = 2.times { assert_equal "true", render_age }
      def test_unrelated = assert Rails.env.test?
    end
  MINI
  File.write("spec/age_spec.rb", <<~SPEC)
    require_relative "../config/environment"
    RSpec.describe "age" do
      it("renders") { 2.times { expect(render_age).to eq("true") } }
      it("unrelated") { expect(Rails.env.test?).to be(true) }
    end
  SPEC
end

def verify(mutants, operator, status, ids)
  column = SOURCE.index(operator) + 1
  matches = mutants.select do |m|
    m["mutatorName"] == "EqualityOperator" && m["replacement"] == operator[0] &&
      m.dig("location", "start") == { "line" => 1, "column" => column }
  end
  raise mutants.inspect unless matches.one?

  edit = matches.first
  raise edit.inspect unless edit.dig("location", "end") == { "line" => 1, "column" => column + 2 }

  actual = [edit["status"], edit["coveredBy"], edit.fetch("killedBy", [])]
  raise edit.inspect unless actual == [status, ids, ids]
end

Dir.mktmpdir do |dir|
  Dir.chdir(dir) do
    write_app
    { "minitest" => "minitest:AgeTest#test_render", "rspec" => "rspec:spec/age_spec.rb[1:1]" }.each do |runner, id|
      env = { "PATH" => "#{File.dirname(RbConfig.ruby)}:#{ENV.fetch("PATH")}" }
      logs, status = Open3.capture2e(env, CLI, "run", "--runner", runner, "--mutate", PARTIAL, "--reporters", "json")
      raise logs unless status.success?

      edits = JSON.parse(File.read("reports/mutation/mutation.json")).fetch("files").fetch(PARTIAL).fetch("mutants")
      verify(edits, ">=", "Killed", [id])
      verify(edits, "<=", "NoCoverage", [])
      raise "Template changed" unless File.read(PARTIAL) == SOURCE
    end
  end
end
