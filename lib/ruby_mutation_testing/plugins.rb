# frozen_string_literal: true

require "English"

# Registration API shared by Ruby extensions and the test adapters.
module RubyMutationTesting
  def self.register(name, handler, replace: false)
    registry = Thread.current[:rmt_plugins] or raise "Registration outside plugin loading"
    registry.register(name, handler, replace:)
  end

  # Loads one ordered set of handlers and releases them in reverse order.
  class Plugins
    HOOKS = %i[ignore check before_run after_run report].freeze

    def initialize(paths)
      @handlers = {}
      previous = Thread.current[:rmt_plugins]
      begin
        Thread.current[:rmt_plugins] = self
        paths.each do |path|
          files = File.directory?(path) ? Dir.glob("*.rb", base: path).map { File.join(path, it) } : [path]
          raise "No Ruby plugins in #{path}" if files.empty?

          files.each do |file|
            @registered = false
            load File.expand_path(file), true
            raise "No extension registered in #{file}" unless @registered
          end
        end
      ensure
        Thread.current[:rmt_plugins] = previous
        close if $ERROR_INFO
      end
    end

    def register(name, handler, replace:)
      raise ArgumentError, "Expected plugin name" unless name.is_a?(String) && !name.strip.empty?
      raise ArgumentError, "No supported hooks for #{name}" unless HOOKS.any? { handler.respond_to?(it) }

      if @handlers.key?(name)
        raise ArgumentError, "Duplicate plugin #{name}" unless replace

        previous = @handlers.delete(name)
        previous.close if previous.respond_to?(:close)
      end
      @handlers[name] = handler
      @registered = true
    end

    def ignore(path, source, edits)
      edits.map do |edit|
        next if edit["ignored"]

        reason(:ignore, path, source, edit)
      end
    end

    def check(request)
      return if request["active"].to_s.empty? && !request["mutant"]

      reason(:check, request)
    end

    def before_run(request)
      raise "Expected minitest or rspec" unless %w[minitest rspec].include?(request["runner"])

      @handlers.each_value { it.before_run(request) if it.respond_to?(:before_run) }
    end

    def after_run(request, results)
      @handlers.values.reverse_each { it.after_run(request, results) if it.respond_to?(:after_run) }
    end

    def report(result)
      @handlers.each_value { it.report(result) if it.respond_to?(:report) }
      nil
    end

    def close
      handlers = @handlers.values
      @handlers.clear
      failures = []
      handlers.reverse_each do |handler|
        handler.close if handler.respond_to?(:close)
      rescue StandardError => e
        failures << e
      end
      raise failures.first unless failures.empty?
    end

    private

    def reason(hook, *)
      @handlers.each do |name, handler|
        next unless handler.respond_to?(hook)

        value = handler.public_send(hook, *)
        next if value.nil?
        unless value.is_a?(String) && !value.strip.empty?
          raise TypeError, "#{name}.#{hook} must return nil or a nonempty reason"
        end

        return value
      end
      nil
    end
  end
end

if $PROGRAM_NAME == __FILE__
  require "json"
  require "timeout"

  request = JSON.parse($stdin.read)
  destination = ARGV.fetch(0)
  $stdout.reopen($stderr)
  Timeout.timeout(request.fetch("timeout")) do
    plugins = RubyMutationTesting::Plugins.new(request.fetch("paths"))
    begin
      result = case request.fetch("hook")
               when "ignore" then plugins.ignore(*request.fetch("arguments"))
               when "report" then plugins.report(request.fetch("arguments"))
               else raise "Unexpected plugin hook"
               end
      File.write(destination, JSON.generate(result))
    ensure
      plugins.close
    end
  end
end
