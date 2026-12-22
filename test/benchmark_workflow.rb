# frozen_string_literal: true

require "digest"
require "open3"
require "tmpdir"
require "yaml"

workflow = YAML.load_file(".github/workflows/publish.yml")
jobs = workflow.fetch("jobs")
abort unless jobs.fetch("benchmark").fetch("if") == "github.event_name == 'push' && github.ref == 'refs/heads/main'"
abort if jobs.fetch("benchmark").key?("needs")
package = jobs.fetch("package")
abort unless package.fetch("if").include?("github.event_name == 'workflow_dispatch'")
inputs = workflow.dig("on", "workflow_dispatch", "inputs")
abort unless %w[darwin_run darwin_sha256].all? { inputs.dig(it, "required") }
candidate = YAML.load_file(".github/workflows/darwin-trial.yml")
abort unless candidate.fetch("jobs").keys == ["cross-build"]
abort unless candidate.dig("on", "workflow_dispatch", "inputs", "builder", "default") == "ubuntu-24.04-arm"
targets = package.dig("strategy", "matrix", "include")
abort unless targets.size == 5 && package.fetch("runs-on") == "${{ matrix.runner }}"
darwin = targets.select { it["platform"] == "arm64-darwin" }
abort unless darwin.one?
abort unless darwin.first["runner"] == "ubuntu-24.04"
import = package.fetch("steps").find { it["if"] == "matrix.platform == 'arm64-darwin'" }.fetch("run")
fetch_candidate = <<~BASH
  gh() {
    if [[ "$1" == api ]]; then
      echo ".github/workflows/darwin-trial.yml workflow_dispatch v1 $HEAD_SHA success"
    else
      mkdir candidate
      cd candidate
      printf candidate > ruby-mutation-testing-1-arm64-darwin.gem
      sha256sum *.gem > ruby-mutation-testing-1-arm64-darwin.gem.sha256
      cd ..
    fi
  }
BASH
sha = Digest::SHA256.hexdigest("candidate")
[["abc", sha, true], ["def", sha, false], ["abc", "0" * 64, false]].each do |head, digest, expected|
  Dir.mktmpdir do |dir|
    env = { "GITHUB_SHA" => "abc", "GITHUB_REF_NAME" => "v1", "HEAD_SHA" => head, "SHA256" => digest, "RUN_ID" => "1" }
    _, status = Open3.capture2(env, "bash", "-ec", fetch_candidate + import, chdir: dir)
    abort unless status.success? == expected
  end
end
abort unless jobs.dig("dogfood", "needs") == "package" && jobs.dig("publish", "needs").include?("dogfood")
abort unless jobs.fetch("test").fetch("steps").any? { it["run"] == "sh script/ci.sh test" }
publish = jobs.fetch("publish")
abort if publish.fetch("needs").include?("benchmark")
steps = publish.fetch("steps")
gate = steps.index { it["name"]&.start_with?("Block publishing") }
abort unless gate < steps.index { it["uses"]&.start_with?("rubygems/configure-") }

verify = steps.find { it["name"]&.start_with?("Verify all") }.fetch("run")
Dir.mktmpdir do |dir|
  [*targets.map { "-#{it.fetch("platform")}" }, ""].each do |suffix|
    name = "ruby-mutation-testing-1#{suffix}.gem"
    File.write(File.join(dir, name), suffix)
    File.write(File.join(dir, "#{name}.sha256"), "#{Digest::SHA256.hexdigest(suffix)}  #{name}\n")
  end
  [true, false].each do |valid|
    File.write(File.join(dir, "ruby-mutation-testing-1.gem"), "changed") unless valid
    _, status = Open3.capture2e({ "GITHUB_REF_NAME" => "v1" }, "bash", "-ec", verify, chdir: dir)
    abort unless status.success? == valid
  end
end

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
