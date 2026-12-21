# frozen_string_literal: true

require "open3"
require "yaml"

jobs = YAML.load_file(".github/workflows/publish.yml").fetch("jobs")
abort unless jobs.fetch("benchmark").fetch("if") == "github.event_name == 'push' && github.ref == 'refs/heads/main'"
abort if jobs.fetch("benchmark").key?("needs")
abort unless jobs.fetch("package").fetch("if").include?("github.event_name == 'workflow_dispatch'")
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
