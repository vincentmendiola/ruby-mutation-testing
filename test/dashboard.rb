# frozen_string_literal: true

require "net/http"
require "stringio"

# Exercise the real request builder without contacting the dashboard.
module Net
  class HTTP
    def self.start(host, port, **options)
      raise "Unexpected destination" unless host == "dashboard.stryker-mutator.io" && port == 443 && options[:use_ssl]

      yield self
    end

    def self.put(path, body, headers)
      raise path unless path == "/api/reports/github.com/org/repo/feature%2Fpricing?module=web+app"
      raise "Missing authentication" unless headers["X-Api-Key"] == "fixture"
      raise "Missing content type" unless headers["Content-Type"] == "application/json"
      raise "Unexpected body" unless body == '{"mutationScore":85}'

      Net::HTTPOK.new("1.1", "200", "OK")
    end
  end
end

ENV["STRYKER_DASHBOARD_API_KEY"] = "fixture"
ENV.delete("RMT_DASHBOARD_URL")
ARGV.replace(%w[https://dashboard.stryker-mutator.io/api/reports github.com/org/repo feature/pricing] + ["web app"])
$stdin = StringIO.new('{"mutationScore":85}')
load File.expand_path("../src/dashboard.rb", __dir__)

ARGV[0] = "https://example.invalid/reports"
begin
  $stderr = StringIO.new
  load File.expand_path("../src/dashboard.rb", __dir__)
  raise "Untrusted host accepted"
rescue SystemExit => e
  raise if e.success? || !$stderr.string.include?("RMT_DASHBOARD_URL")
ensure
  $stderr = STDERR
end
