# StrykerJS feature map

Reference revision [StrykerJS v10.2.0](https://github.com/stryker-mutator/stryker-js/tree/v10.2.0). This table maps the [core option registry](https://github.com/stryker-mutator/stryker-js/blob/v10.2.0/packages/api/schema/stryker-core.json) to the Ruby CLI. The release uses Ruby semantics and a versioned JSON config. A mapping describes intended behavior. Consult the [reviewed revision's jobs](https://github.com/yknx4/ruby-mutation-testing/pull/25/checks) for evidence.

| Upstream options | Ruby behavior | Checks and tracking |
| --- | --- | --- |
| testRunner, packageManager, commandRunner | Only Minitest and RSpec are in scope. Bundler loads a Gemfile when present. Arbitrary test commands and JavaScript package managers are outside this contract. | test/package.rb, test/runner_test.rb · #1 #3 #5 |
| mutate, testFiles, ignorePatterns, mutator, ignorers | Ordered globs, UTF-16 ranges, independent test paths, sandbox exclusions, directives, operator IDs and plugin ignores | src/project.rs, src/mutate/tests.rs, tests/cli.rs · #3 #4 #13–16 |
| checkers, checkerNodeArgs, disableTypeChecks, tsconfigFile | Target Ruby and Action View syntax checks. Configure project type checkers, arguments and project configs via repeatable shell commands or Ruby hooks. TypeScript-specific transforms do not apply. | tests/cli.rs, test/runner_plugins.rb · #6 #19 |
| buildCommand, inPlace, symlinkNodeModules, tempDirName, cleanTempDir | Build hook, per-worker copy, explicit journaled in-place mode, Bundler dependency resolution, temp directory and retention options. Node module sharing does not apply. | src/workspace.rs, tests/cli.rs · #10 #19 |
| coverageAnalysis, ignoreStatic, dryRunOnly, allowEmpty | SimpleCov per-test, all or off. Explicit static policy, original-only runs and opt-in empty selections | src/coverage.rs, test/runner_test.rb, tests/cli.rs · #7–9 |
| concurrency, maxConcurrentTestRunners, maxTestRunnerReuse | One worker bound replaces the deprecated concurrent-runner option. Linux preload reuse limit, single-worker fallback and database isolation | src/process.rs, test/runner_rails.rb, script/benchmark.rb · #10–12 |
| timeoutFactor, timeoutMS, dryRunTimeoutMinutes, disableBail, testRunnerNodeArgs | Time factor, milliseconds of grace, baseline in seconds, no-bail and repeatable Ruby arguments | src/process.rs, tests/cli.rs, script/dogfood.rb · #6 #10 |
| incremental, incrementalFile, force | Atomic snapshots, resume journal, scoped force and independent project view. Conservative invalidation across code changes. | src/cache.rs, tests/cli.rs · #16–18 |
| logLevel, fileLogLevel, warnings, allowConsoleColors | Console and file levels, warning suppression, terminal detection and color opt-out | tests/cli.rs, src/report.rs · #19 #20 |
| plugins, appendPlugins | Replace or append Ruby files or directories, register [four extension roles](plugins.md) and clean up | src/plugins.rs, test/runner_plugins.rb, test/dogfood_test.rb · #19 |
| reporters, clearTextReporter, dashboard, eventReporter, htmlReporter, jsonReporter, thresholds | [Eight reporters](reporting.md), offline HTML, JSON schema validation, mock Dashboard transport and configurable gates | src/report.rs, test/dashboard.rb, test/package.rb · #20 |
| init, run, editor server | CLI, Ruby API, Rake and framed JSON-RPC with configure, discover, mutationTest and reportMutationTestProgress | src/server.rs, tests/editor.rs, test/package.rb · #19 #21 |

## Ruby-specific boundaries

- [Catalog](catalog.md) maps all 18 upstream families to Ruby operators and names Rails exclusions. Rails inference uses lexical evidence. Unknown runtime metaprogramming and arbitrary aliases can prevent framework matches. ERB edits require a proven mapping to original template bytes.
- [SimpleCov](coverage.md) tracks test definitions. Multiple examples at one definition are selected together. Expression branch evidence is available for instrumentable Ruby. ERB uses template line data plus a separate instrumented render for mapped expressions. Complex constructs that cannot safely accept an activation switch use a fresh Ruby process.
- The cache favors re-execution when source identity is uncertain. It recognizes safe leading blank-line shifts. Other moved code can cause extra work.
- The release workflow verifies package installation on five platforms and runs the tool against its Ruby launcher and extension registry. Only pushes to `main` benchmark the PR workload. See #22–24 for release evidence. Publication requires separate authorization.
