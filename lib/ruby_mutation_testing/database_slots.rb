# frozen_string_literal: true

require "rails"
require "active_record"
require "active_record/database_configurations"

module RubyMutationTesting
  # Render the same ERB, shared settings, URL overrides and hidden connections
  # that Rails uses. Do this before booting any parallel suite.
  module DatabaseSlots
    ENDPOINT = %i[adapter database host hostaddr port socket service username].freeze
    TEST_NAME = /(?:\A|[_.-])test(?:[_.-]|[0-9]|\z)/

    def self.current(shared)
      raw = Rails::Application::Configuration.new(Pathname.pwd).database_configuration
      configs = ActiveRecord::DatabaseConfigurations.new(raw).configs_for(env_name: "test", include_hidden: true)
      endpoints = configs.to_h do |config|
        [config.name, config.configuration_hash.values_at(*ENDPOINT)]
      end
      raise "Missing Rails database configuration" unless endpoints.key?("primary") && endpoints.size == configs.size

      yield endpoints if block_given?
      validate_readers(endpoints, shared)
      WorkerDatabase.new(ENV["DATABASE_URL"], []).check(configs.find { it.name == "primary" }) if ENV["DATABASE_URL"]
      endpoints
    rescue StandardError, SyntaxError
      raise "Cannot verify Rails test connections. Check database.yml and --shared-read-only names.", cause: nil
    end

    def self.validate_readers(endpoints, shared)
      readers = shared.map do |name|
        adapter, database, *, user = endpoints.fetch(name)
        unless adapter == "postgresql" && test_database?(database) && !user.to_s.empty?
          raise "Expected a PostgreSQL test database and login"
        end

        database.downcase
      end
      endpoints.except(*shared).each_value do |_, database, *|
        raise "Writable database overlaps a shared reader" if readers.include?(database.to_s.downcase)
      end
    end

    # Serial discovery can use an in-memory connection. Parallel preparation
    # requires a named test database for every slot, including unused pools.
    def self.matches?(config, expected)
      adapter, database = expected
      return false unless test_name(adapter, database) || (adapter == "sqlite3" && database == ":memory:")

      config.configuration_hash.values_at(*ENDPOINT) == expected
    end

    def self.test_database?(database)
      database.is_a?(String) && database.match?(TEST_NAME) && database.match?(/\A[A-Za-z0-9_.-]{1,63}\z/)
    end

    # Only this disposable planning process changes its slot environment.
    # Return just endpoint fields for the pool guard, never passwords.
    def self.plan(slots, shared, consumers: false)
      endpoints = slots.map.with_index(1) do |values, id|
        ENV.update(values.to_h)
        # Each numbered consumer starts its worker IDs over at one.
        ENV["RMT_WORKER"] = consumers ? "1" : id.to_s
        current(shared) do |connections|
          connections.each do |name, (adapter, database, *)|
            return { invalid_connection: name } unless test_name(adapter, database)
          end
        end
      end
      return "database-configuration" unless endpoints.all? { it.keys.sort == endpoints.first.keys.sort }
      return "database-overlap" unless isolated?(endpoints, shared)

      endpoints
    rescue StandardError, SyntaxError
      "database-configuration"
    end

    def self.test_name(adapter, database)
      return unless %w[postgresql mysql2 trilogy sqlite3].include?(adapter)

      name = adapter == "sqlite3" ? File.basename(database) : database
      name.downcase if test_database?(name)
    end

    # Different basenames can still point to the same SQLite file.
    def self.isolated_file?(database)
      return false if File.symlink?(database)
      return true unless File.exist?(database)

      File.stat(database).nlink == 1
    end

    def self.isolated?(slots, shared)
      readers = slots.first.slice(*shared)
      owners = readers.values.to_h { |endpoint| [endpoint[1].downcase, :shared] }
      slots.each_with_index.all? do |endpoints, index|
        endpoints.slice(*shared) == readers && endpoints.except(*shared).values.all? do |adapter, database, *|
          next false if adapter == "sqlite3" && !isolated_file?(database)

          name = test_name(adapter, database)
          (owners[name] ||= index) == index
        end
      end
    end
  end
end
