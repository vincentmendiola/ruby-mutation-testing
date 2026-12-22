# frozen_string_literal: true

require "open3"
require "tmpdir"
require "pg"
require "active_record"
require_relative "../lib/ruby_mutation_testing/runner"

# Never use an existing server or open a TCP port.
def with_cluster
  ENV.delete_if { |key, _| key.start_with?("PG") || key.end_with?("DATABASE_URL") }
  Dir.mktmpdir("rmt-", "/tmp") do |dir|
    ENV.update("PGHOST" => dir, "PGUSER" => "owner", "PGDATA" => "#{dir}/data", "RAILS_ENV" => "test")
    system("initdb", "-A", "trust", "-U", "owner", "--no-sync", out: File::NULL, exception: true)
    system("pg_ctl", "-o", "-h '' -k #{dir}", "-l", "#{dir}/log", "-w", "start", exception: true)
    begin
      PG.connect(dbname: "postgres") { it.exec("CREATE DATABASE catalog_test") }
      PG.connect(dbname: "catalog_test") { yield it }
    ensure
      system("pg_ctl", "-m", "immediate", "-w", "stop", exception: true)
    end
  end
end

def configure_catalog
  url = "postgresql://reader@#{ENV.fetch("PGHOST").gsub("/", "%2F")}/catalog_test"
  ENV["RMT_DATABASE_URL"] = "postgresql://localhost/shop_test_{worker}"
  ENV["RMT_CATALOG_DATABASE_URL"] = url
  ENV["RMT_WORKER"] = "1"
  runner = RubyMutationTesting::Runner.new(
    "rails" => true, "output" => "unused", "shared_read_only" => ["catalog"], "database_names" => %w[primary catalog],
  )
  runner.send(:guard_database)
  ActiveRecord::Base.configurations = { "test" => { "catalog" => { "url" => url } } }
  config = ActiveRecord::Base.configurations.configs_for(env_name: "test", name: "catalog")
  ActiveRecord::Base.establish_connection(config.dup)
end

def rejects_connection(message)
  yield
  abort "Unsafe connection accepted"
rescue RuntimeError => e
  raise unless e.message.include?(message)
end

def check_grants(owner, connection)
  {
    "GRANT UPDATE (id) ON items TO reader" => "REVOKE UPDATE (id) ON items FROM reader",
    "GRANT DELETE ON items TO PUBLIC" => "REVOKE DELETE ON items FROM PUBLIC",
    "GRANT USAGE ON SEQUENCE serials TO reader" => "REVOKE USAGE ON SEQUENCE serials FROM reader",
    "GRANT CREATE ON SCHEMA public TO reader" => "REVOKE CREATE ON SCHEMA public FROM reader",
    "CREATE SCHEMA owned AUTHORIZATION reader" => "DROP SCHEMA owned",
    "GRANT EXECUTE ON FUNCTION elevated() TO reader" => "REVOKE EXECUTE ON FUNCTION elevated() FROM reader",
    "GRANT UPDATE ON LARGE OBJECT 42 TO reader" => "REVOKE UPDATE ON LARGE OBJECT 42 FROM reader",
    "GRANT UPDATE ON LARGE OBJECT 42 TO PUBLIC" => "REVOKE UPDATE ON LARGE OBJECT 42 FROM PUBLIC",
    "GRANT owner TO reader" => "REVOKE owner FROM reader",
    "ALTER ROLE reader RESET default_transaction_read_only" => "ALTER ROLE reader SET default_transaction_read_only=on",
  }.each do |grant, revoke|
    owner.exec(grant)
    rejects_connection("shared read-only") { connection.reconnect! }
    raise if connection.connected?

    owner.exec(revoke)
    connection.reconnect!
  end
end

def install_slot_guard
  runner = RubyMutationTesting::Runner.new(
    "rails" => true, "output" => "unused", "shared_read_only" => ["catalog"], "rails_slots" => true,
  )
  runner.send(:guard_database)
  require "rails"
  require "active_record/railtie"
end

def boot_slot(owner)
  Dir.mktmpdir do |dir|
    Dir.mkdir("#{dir}/config")
    File.write("#{dir}/config/database.yml", <<~YAML)
      test:
        primary: &primary
          adapter: postgresql
          database: shop_test<%= ENV["TEST_ENV_NUMBER"] %>
        replica:
          <<: *primary
          replica: true
        catalog:
          adapter: postgresql
          database: catalog_test
          username: <%= Rails.application.config.x.catalog_user %>
    YAML
    check_slot_grants(owner, dir)
  end
end

def check_slot_grants(owner, dir)
  env = { "TEST_ENV_NUMBER" => "2", "RMT_WORKER" => "2" }
  command = [env, RbConfig.ruby, File.expand_path(__FILE__), "slot"]
  system(*command, chdir: dir, exception: true)
  owner.exec("GRANT UPDATE ON items TO reader")
  logs, status = Open3.capture2e(*command, chdir: dir)
  raise logs if status.success? || !logs.include?("shared read-only")
ensure
  owner.exec("REVOKE UPDATE ON items FROM reader")
end

if ARGV.first == "slot"
  install_slot_guard
  class Catalog < ActiveRecord::Base
    self.abstract_class = true
  end

  class Shop < Rails::Application
    config.root = Dir.pwd
    config.eager_load = false
    config.x.catalog_user = "reader"
    config.active_record.maintain_test_schema = false
    config.after_initialize do
      Catalog.establish_connection(:catalog).with_connection do |connection|
        raise unless connection.select_value("SELECT id FROM items") == 7
      end
    end
  end
  Shop.initialize!
  exit
end

with_cluster do |owner|
  owner.exec(<<~SQL)
    CREATE ROLE reader LOGIN;
    ALTER ROLE reader SET default_transaction_read_only = on;
    REVOKE CREATE ON SCHEMA public FROM PUBLIC;
    CREATE TABLE items (id integer);
    CREATE SEQUENCE serials;
    SELECT lo_create(42);
    CREATE FUNCTION elevated() RETURNS int LANGUAGE SQL SECURITY DEFINER AS 'SELECT 1';
    REVOKE EXECUTE ON FUNCTION elevated() FROM PUBLIC;
    INSERT INTO items VALUES (7);
    GRANT SELECT ON items TO reader;
  SQL
  boot_slot(owner)
  configure_catalog.with_connection do |connection|
    raise unless connection.select_value("SELECT id FROM items") == 7

    check_grants(owner, connection)
    connection.reset!
    raise unless connection.select_value("SELECT id FROM items") == 7
  end
  url = ENV.fetch("RMT_CATALOG_DATABASE_URL").sub("reader@", "owner@")
  ActiveRecord::Base.configurations = { "test" => { "catalog" => { "url" => url } } }
  2.times { rejects_connection("worker database") { ActiveRecord::Base.establish_connection(:catalog) } }
end
