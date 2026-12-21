# frozen_string_literal: true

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
