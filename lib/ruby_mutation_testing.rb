# frozen_string_literal: true

# Run the packaged mutation engine in a child process and return its exit code.
module RubyMutationTesting
  LIB = File.expand_path("ruby_mutation_testing", __dir__)
  BINARY = File.expand_path("../target/release/ruby-mutation-testing", __dir__)

  def self.run(*args, replace: false)
    command = [{ "RMT_LIB" => LIB }, [BINARY, BINARY], *args]
    Process.exec(*command) if replace
    pid = Process.spawn(*command)
    status = Process.wait2(pid).last
    status.exitstatus || (128 + status.termsig)
  rescue Errno::ENOENT
    warn "Mutation testing needs the native gem for Linux or Apple Silicon macOS. " \
         "Check Bundler's force_ruby_platform setting. The Ruby coverage collector remains available."
    2
  end
end
