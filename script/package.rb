# frozen_string_literal: true

require "digest"
require "fileutils"
require "rubygems/package"

Dir.chdir(File.expand_path("..", __dir__)) do
  spec = Gem::Specification.load("ruby-mutation-testing.gemspec") or abort "Invalid gemspec"
  FileUtils.mkdir_p("pkg")
  Gem::Package.build(spec, false, false, "pkg/#{spec.file_name}")
  Dir.chdir("pkg") do
    File.write("#{spec.file_name}.sha256", "#{Digest::SHA256.file(spec.file_name)}  #{spec.file_name}\n")
  end
end
