# frozen_string_literal: true

module RubyMutationTesting
  # Collect only successful jobs from this checkout and workflow attempt.
  # SimpleCov resultsets alone do not record exit status or revision.
  class RSpecBaseline
    class << self
      def collate(paths, expected:, &)
        directory = output_directory(paths, &)
        SimpleCov.collate(paths)
        baseline = File.join(directory, "rspec-baseline.json")
        manifest_path = File.join(directory, "coverage-manifest.json")
        remove_previous(baseline)
        remove_previous(manifest_path)
        provenance = identity
        names = command_names(paths, expected)
        workers = paths.zip(names).map { |path, name| worker(path, provenance.merge(command_name: name)) }
        sha256 = coverage_digest(directory, names, provenance[:commit])
        manifest = coverage_manifest(expected, provenance, sha256)
        File.binwrite(manifest_path, manifest)
        return unless workers.all?

        write(baseline,
              { coverage_sha256: sha256, manifest_sha256: Digest::SHA256.hexdigest(manifest), workers: })
      end

      private

      def output_directory(paths, &)
        SimpleCov.configure(&) if block_given?
        directory = SimpleCov.coverage_path
        if paths.any? { |path| File.identical?(directory, File.dirname(path)) }
          raise ArgumentError, "Use a separate collation directory from every worker"
        end

        directory
      end

      def remove_previous(path)
        File.delete(path)
      rescue Errno::ENOENT
        nil
      end

      def command_names(paths, expected)
        names = paths.map { |path| command_name(path) }
        unless names.sort == expected.sort && names.uniq == names
          raise ArgumentError, "Missing, duplicate or unexpected coverage shards"
        end

        names
      end

      def command_name(path)
        results = JSON.parse(File.binread(path))
        return results.keys.first if results.is_a?(Hash) && results.one? && !results.keys.first.empty?

        raise ArgumentError, "Expected one SimpleCov command per resultset"
      end

      def worker(path, provenance)
        fields = provenance.transform_keys(&:to_s).merge("resultset_sha256" => Digest::SHA256.file(path).hexdigest)
        receipt = read_payload(File.join(File.dirname(path), "rspec-worker.json"))
        unless receipt == fields.merge("status" => "passed")
          raise ArgumentError, "Missing or incompatible RSpec coverage shard receipt"
        end

        data = read_payload(File.join(File.dirname(path), "rspec-baseline.json"))
        data if data && data >= fields
      end

      def read_payload(path)
        envelope = JSON.parse(File.binread(path))
        return unless envelope.is_a?(Hash) && (payload = envelope["payload"]).is_a?(String)
        return unless Digest::SHA256.hexdigest(payload) == envelope["sha256"]

        data = JSON.parse(payload)
        data if data.is_a?(Hash)
      rescue SystemCallError, JSON::ParserError
        nil
      end

      def coverage_digest(directory, names, commit)
        coverage = File.binread(File.join(directory, "coverage.json"))
        meta = JSON.parse(coverage).fetch("meta")
        unless meta["commit"] == commit && meta.fetch("command_names").sort == names.sort
          raise ArgumentError, "Incompatible collated SimpleCov report"
        end

        Digest::SHA256.hexdigest(coverage)
      end

      def coverage_manifest(expected, provenance, sha256)
        run_id = "#{provenance[:run_id]}-#{provenance[:attempt]}"
        shards = expected.map do |command_name|
          { command_name:, status: "passed", commit: provenance[:commit], run_id:, runner: "rspec" }
        end
        JSON.generate(sha256:, run_id:, runner: "rspec", expected:, shards:)
      end
    end
  end
end
