# frozen_string_literal: true

require "net/http"
require "uri"

base, project, version, component = ARGV
uri = URI.parse(base)
unless uri.is_a?(URI::HTTPS) && uri.host && !uri.userinfo && !uri.query && !uri.fragment
  abort "Dashboard requires HTTPS"
end
# A checked-in project configuration cannot redirect the default dashboard credential.
trusted = uri.hostname == "dashboard.stryker-mutator.io" && uri.port == 443
key = ENV.fetch("STRYKER_DASHBOARD_API_KEY", nil) if trusted || ENV["RMT_DASHBOARD_URL"] == base
abort "Set STRYKER_DASHBOARD_API_KEY and confirm custom hosts with RMT_DASHBOARD_URL" if key.to_s.empty?
segments = project.split("/") + [version]
abort "Invalid dashboard path" if segments.intersect?(["", ".", ".."])
uri.path = ([uri.path.delete_suffix("/")] + segments.map { URI.encode_uri_component(it) }).join("/")
uri.query = URI.encode_www_form(module: component) if component
Net::HTTP.start(uri.hostname, uri.port, use_ssl: true, open_timeout: 10, read_timeout: 60) do |http|
  response = http.put(uri.request_uri, $stdin.read, "Content-Type" => "application/json", "X-Api-Key" => key)
  abort "Dashboard returned HTTP #{response.code}" unless response.is_a?(Net::HTTPSuccess)
end
