module RubyMutationTesting
  LIB = File.expand_path("ruby_mutation_testing", __dir__)
  BINARY = File.expand_path("../target/release/ruby-mutation-testing", __dir__)

  def self.run(*args)
    pid = Process.spawn({ "RMT_LIB" => LIB }, [BINARY, BINARY], *args)
    status = Process.wait2(pid).last
    status.exitstatus || 128 + status.termsig
  end
end
