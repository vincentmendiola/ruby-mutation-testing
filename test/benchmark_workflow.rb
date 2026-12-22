# frozen_string_literal: true

require "open3"
require "yaml"

workflow = YAML.load_file(".github/workflows/publish.yml")
jobs = workflow.fetch("jobs")
abort unless jobs.fetch("benchmark").fetch("if") == "github.event_name == 'push' && github.ref == 'refs/heads/main'"
abort if jobs.fetch("benchmark").key?("needs")
package = jobs.fetch("package")
abort unless package.fetch("if").include?("github.event_name == 'workflow_dispatch'")
mac = workflow.dig("on", "workflow_dispatch", "inputs", "macos_runner")
abort unless mac.values_at("type", "default", "options") == ["choice", "macos-15", %w[macos-15 macos-26]]
targets = package.dig("strategy", "matrix", "include")
abort unless targets.size == 5 && package.fetch("runs-on") == "${{ matrix.runner }}"
darwin = targets.select { it["platform"] == "arm64-darwin" }
abort unless darwin.one?
abort unless darwin.first["runner"] == "${{ inputs.macos_runner == 'macos-26' && 'macos-26' || 'macos-15' }}"
abort unless jobs.dig("dogfood", "needs") == "package" && jobs.dig("publish", "needs").include?("dogfood")
abort unless jobs.fetch("test").fetch("steps").any? { it["run"] == "sh script/ci.sh test" }
publish = jobs.fetch("publish")
abort if publish.fetch("needs").include?("benchmark")
steps = publish.fetch("steps")
gate = steps.index { it["name"]&.start_with?("Block publishing") }
abort unless gate < steps.index { it["uses"]&.start_with?("rubygems/configure-") }

# Exercise the actual shell branches without posting issues or requesting credentials.
report = jobs.fetch("report-regression").fetch("steps").first.fetch("run")
stub = <<~BASH
  gh() {
    if [[ "$1 $2" == 'issue list' ]]; then
      echo "$ISSUE"
      return "$API_STATUS"
    fi
    echo "$2"
  }
BASH
[["", 0, "create"], ["9", 0, "comment"], ["", 1, ""]].each do |issue, status, action|
  env = { "ISSUE" => issue, "API_STATUS" => status.to_s }
  output, result = Open3.capture2(env, "bash", "-ec", stub + report)
  abort unless output.strip == action && result.success? == status.zero?

  _, result = Open3.capture2(env, "bash", "-ec", stub + steps.fetch(gate).fetch("run"))
  abort unless result.success? == (status.zero? && issue.empty?)
end
