# frozen_string_literal: true

require "fileutils"
require "json"
require "open3"
require "sqlite3"
require "tmpdir"
require "active_record"
require "active_record/database_configurations"
require_relative "../lib/ruby_mutation_testing/runner"

RUNNER = File.expand_path("../lib/ruby_mutation_testing/runner.rb", __dir__)

def write_app
  FileUtils.mkdir_p(%w[config test])
  File.write("config/database.yml", "test:\n  adapter: sqlite3\n  database: shared_test.sqlite3\n")
  File.write("config/environment.rb", <<~RUBY_APP)
    require "rails"
    require "active_record/railtie"
    class Shop < Rails::Application
      config.root = Dir.pwd
      config.eager_load = false
      config.active_record.maintain_test_schema = false
    end
    Shop.initialize!
    BOOT_PID = Process.pid
    ActiveRecord::Base.connection_pool.with_connection do |connection|
      connection.execute("CREATE TEMP TABLE boot_session(id INTEGER)")
      connection.execute("INSERT INTO events VALUES ('boot')")
    end
  RUBY_APP
  File.write("test/test_helper.rb", <<~HELPER)
    require_relative "../config/environment"
    require "rails/test_help"
    class ActiveSupport::TestCase
      parallelize workers: 4, threshold: 0
    end
  HELPER
  File.write("test/shop_test.rb", <<~TEST)
    require "test_helper"
    class ShopTest < ActiveSupport::TestCase
      test "uses the isolated test database" do
        assert_equal "test", Rails.env
        assert_equal "1", ENV.fetch("PARALLEL_WORKERS")
        assert_equal "2", ENV.fetch("RMT_WORKER")
        ActiveRecord::Base.connection_pool.with_connection do |connection|
          assert_equal ["worker 2", "boot"], connection.select_values("SELECT event FROM events")
          if ENV["RMT_ACTIVE"]
            refute_equal BOOT_PID, Process.pid
            assert_empty connection.select_values("SELECT name FROM sqlite_temp_master WHERE name = 'boot_session'")
          else
            assert_equal BOOT_PID, Process.pid
          end
        end
      end
    end
  TEST
end

def invoke(override: nil, preload: false, single: false)
  template = "sqlite3://#{Dir.pwd}/shop_test_{worker}.sqlite3"
  env = { "RMT_DATABASE_URL" => template, "DATABASE_URL" => template.sub("{worker}", "2"),
          "PRIMARY_DATABASE_URL" => override, "RMT_ACTIVE" => nil, "PARALLEL_WORKERS" => "8", }
  env["RMT_DATABASE_URL"] = nil if single
  request = { runner: "minitest", worker: 2, rails: true, files: ["test/shop_test.rb"], output: "result.json",
              preload:, }
  File.write("request.json", JSON.generate(request))
  input = preload ? "#{JSON.generate(active: "1", output: "child.json")}\n" : ""
  logs, status = Open3.capture2e(env, RbConfig.ruby, RUNNER, "request.json", stdin_data: input)
  output = preload && status.success? ? "child.json" : "result.json"
  raise logs unless File.file?(output)

  result = JSON.parse(File.read(output))
  verify_run(result, status, logs, override)
end

def verify_run(result, status, logs, override)
  if override
    raise [logs, result].inspect if status.success? || !result.fetch("error").include?("worker database")
  else
    raise [logs, result].inspect unless status.success? && result.fetch("tests").map { it["status"] } == ["passed"]
  end
end

def events(file)
  SQLite3::Database.open(file) { it.execute("SELECT event FROM events").flatten }
end

# Delay the reaper's initialization until the first check has observed it.
def check_thread_guard
  worker = Object.new.extend(RubyMutationTesting::Preloader)
  thread = Thread.new { sleep }
  worker.define_singleton_method(:sleep) do |_duration|
    thread.name = "AR Pool Reaper"
    thread.thread_variable_set(:fork_safe, true)
  end
  worker.send(:wait_for_safe_threads)
  raise unless thread.thread_variable_get(:fork_safe)

  thread.name = "application worker"
  worker.define_singleton_method(:sleep) { |_duration| nil }
  begin
    worker.send(:wait_for_safe_threads)
    abort "Unexpected thread accepted"
  rescue RuntimeError => e
    raise unless e.message == "Unsafe preload: background threads present"
  end

  check_verbose_threads(worker, thread)
ensure
  thread&.kill&.join
end

def check_verbose_threads(worker, thread)
  worker.instance_variable_set(:@request, { "verbose" => true })
  unnamed = Thread.new { sleep }
  Thread.pass until unnamed.stop?
  thread.thread_variable_set(:private_data, "secret")
  begin
    worker.send(:wait_for_safe_threads)
    abort "Unexpected thread accepted"
  rescue RuntimeError => e
    raise unless e.message.include?("application worker") && e.message.include?("runner_rails.rb")
    raise if e.message.include?("/") || e.message.include?("secret")
  ensure
    unnamed.kill.join
  end
  thread.name = "/private/secret"
  raise unless worker.send(:thread_label, thread) == "unnamed"
end

check_thread_guard

Dir.mktmpdir do |dir|
  require_relative "../lib/ruby_mutation_testing/database_slots"
  database = File.join(dir, "shop_test.sqlite3")
  File.write(database, "")
  %w[symlink link].each do |kind|
    other = File.join(dir, "shop_test2_#{kind}.sqlite3")
    File.public_send(kind, database, other)
    slots = [database, other].map { { "primary" => ["sqlite3", it] } }
    raise if RubyMutationTesting::DatabaseSlots.isolated?(slots, [])
  end
end

# Verify endpoint identity using only connection configuration, before a network client is created.
guard = RubyMutationTesting::WorkerDatabase.new("postgresql://localhost:5432/shop_test_2", [])
config = { adapter: "postgresql", database: "shop_test_2", host: "localhost", port: 5432 }
guard.check(ActiveRecord::DatabaseConfigurations::HashConfig.new("test", "primary", config))
[{ host: "other" }, { port: 5433 }, { socket: "/tmp/other" }, { hostaddr: "192.0.2.4" }].each do |override|
  guard.check(ActiveRecord::DatabaseConfigurations::HashConfig.new("test", "primary", config.merge(override)))
  abort "Unexpected endpoint accepted"
rescue RuntimeError => e
  raise unless e.message.include?("worker database")
end

Dir.mktmpdir do |dir|
  Dir.chdir(dir) do
    write_app
    [1, 2].each do |id|
      SQLite3::Database.open("shop_test_#{id}.sqlite3") do |db|
        db.execute("CREATE TABLE events(event TEXT)")
        db.execute("INSERT INTO events VALUES (?)", ["worker #{id}"])
      end
    end
    invoke(preload: RUBY_PLATFORM.include?("linux"))
    invoke(override: "sqlite3://#{dir}/shop_test_1.sqlite3")
    invoke(override: "sqlite3://#{dir}/shop_test_1.sqlite3", single: true)
    raise unless events("shop_test_1.sqlite3") == ["worker 1"]
    raise unless events("shop_test_2.sqlite3") == ["worker 2", "boot"]
    raise if File.exist?("shared_test.sqlite3")
  end
end
