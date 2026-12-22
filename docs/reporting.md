# Mutation reports

Choose one or more reporters with `--reporters clear-text,progress,html,json`. The default is `clear-text,progress,html`. The score is the number killed or timed out divided by that count plus survivors and uncovered mutations. Ignored mutations and compile or runtime errors are excluded. With no valid mutations the score is N/A. A configured threshold fails and score-only uploads are rejected. An empty `--diff-scope files` selection skips both the threshold and dashboard upload. If every attempted edit fails to compile, the CLI writes diagnostics and exits with status 2 even in report-only mode. Check the mutant count and error dispositions alongside the score. Use `--threshold 80` to fail below 80% before rounding. The high and low settings control terminal colors independently.

| Reporter | Output |
| --- | --- |
| clear-text | Per-file scores, undetected mutations and a summary. Use `--verbose` for detected and ignored mutations, `--log-tests` for test IDs, and `--max-tests-to-log` to cap each list. |
| progress | Rewrites a terminal counter. Falls back to new lines in CI. |
| progress-append-only | Prints one line per result, even in a terminal. |
| progress-compact | Prints one heartbeat per shard every `--progress-interval` seconds (default 60), immediate errors and timeouts, and a final summary. Takes precedence over other progress reporters and dots. |
| dots | Prints one character per result. A dot means killed, T timeout, S survived, E runtime error, N uncovered and a dash other dispositions. |
| html | A standalone, offline report at `reports/mutation/mutation.html` with a score table and expandable mutation results. |
| json | The complete report at `reports/mutation/mutation.json`. |
| event-recorder | Numbered JSON files in `reports/mutation/events`. Use a fresh `--event-dir` per run to avoid stale files. |
| dashboard | Uploads to the Stryker dashboard by HTTPS PUT. Only runs when explicitly selected. |

Override the output directory with `--output` or choose individual paths with `--html-file` and `--json-file`. Use `--quiet` to suppress terminal reporters. Treat artifacts as source code. HTML, JSON and full dashboard reports include the project's source.

## Check changed lines separately

Use `--changed-threshold` to require a minimum on changed lines while keeping the overall minimum. For a changed-files run, the check uses the same merge base as `--pr`. For a full run, `--changed-base` supplies a comparison ref without narrowing the run.

```sh
bundle exec ruby-mutation-testing run --pr origin/main --diff-scope files \
  --threshold 80 --changed-threshold 75
bundle exec ruby-mutation-testing run --changed-base origin/main \
  --threshold 80 --changed-threshold 75
```

For sharded runs, pass both thresholds and the base to `merge` or `combine`. The check uses the final outcome of each mutation once, even if both runners cover it. To check a completed JSON report from the same gem version later, use `score`. It prints a summary without running tests, rewriting reports or uploading to the dashboard.

```sh
bundle exec ruby-mutation-testing score reports/combined/mutation.json \
  --changed-base origin/main --threshold 80 --changed-threshold 75
```

Use the same clean checkout and plugin configuration. The check verifies the report commit and restores the source globs, ranges, exclusions and Rails mode of each suite. The check discovers expected edits on changed lines and matches their IDs and source against the report. Missing results or mismatched edits exit 2. The reported outcomes determine both scores, so edits ignored at runtime stay out of the denominator. Both checks compare before rounding. A missed minimum exits 1. With no scorable changed edits, only the overall check applies.

Progress reporters show a rough remaining time per shard in seconds, for example `eta=42s`. Mutation estimates use the average rate of completed jobs across all workers since dispatch, excluding baseline time and results resolved before dispatch (including cache hits). Baseline heartbeats estimate only the current pass. To exclude application startup, they measure the rate between two increasing, nonzero completion counts. `eta=?` means the total or rate is still unknown. Slow tests and retries can change the estimate. For the first serial Minitest baseline, the runner counts standard Minitest 6 tests without shuffling them. Custom selection methods and framework filters can leave that total unknown.

### Compact progress

In compact heartbeats and summaries, `mutations=` replaces `completed=`. During a baseline, `mutations=pending` and `tests=2/3` counts tests in the current pass. A `?` means the total is unknown. During mutation execution, `mutations=1/4` counts reported mutations in this shard. Separate baseline failure and timeout diagnostics still use `completed=` for tests.

A successful `--prepare-baseline` or `--dry-run-only` command ends with `phase=prepare-baseline` or `phase=dry-run-only`, the completed test count (for example, `tests=2/2`) and `mutations=not-run`. The count includes skipped tests and excludes filtered tests. To collect shard results, look for `phase=summary`. An empty shard reports `mutations=0/0`.

The original suite shows `pass=1/1` when instrumentation is ruled out, or `pass=1/2` when an instrumented pass is planned. Coverage results or unsuccessful switch placement can still cause the runner to skip the second pass. An instrumented run shows `pass=2/2`. Shared example discovery and a full-suite startup rerun use separate labels, `pass=discovery` and `pass=rerun`. A shard that skips baseline work emits no baseline heartbeat.

During mutation execution, `progress-compact` shows the oldest active mutation’s elapsed time and completed examples out of those selected for this attempt. Each retry or full-suite confirmation starts its own count. The heartbeat shows the current example’s elapsed time and, when safe, its RSpec ID or Minitest source location. Between examples it shows `example=between`, with `startup` and `teardown` before and after the selection.

### Timeouts

The immediate compact failure line identifies the timer that fired. For example, `deadline=mutation limit_ms=2250 attempt_elapsed_ms=2252` means the whole attempt ran out of time. An active `example=` identifies where the suite stopped. Only `deadline=example` means that example exceeded its individual limit. The limit includes any automatic adjustment, including `--example-timeout-ms auto`. The separate `elapsed=` clock measures the shard.

The JSON report records the deadline and resolved limit as `timeoutDeadline` and `timeoutLimitMs`. For a timed-out mutation, `testsCompleted` and `duration` retain the completed tests and their combined runtime in milliseconds. They exclude skipped, excluded and unfinished tests. The additional `elapsed` field measures the whole timed-out runner attempt in milliseconds, including startup and the time spent waiting for the hung test. With `--example-timeout-ms`, the report also records `timedOutTest` when a test was active. The immediate `progress-compact` failure line shows the same ID as `example=...`.

## Split one run across CI jobs

Use the same checkout, configuration, test suite and SimpleCov artifact in every job. In a matrix with `INDEX` from 1 through 8, run the following command once per job. Provision a different database and cache namespace for each job, including the baseline. Worker numbers start over in each process.

```sh
bundle exec ruby-mutation-testing run --runner rspec --static ignore \
  --coverage-file coverage/coverage.json --shard "$INDEX/8" \
  --reporters json --output "reports/shard-$INDEX"
```

Upload each job's `mutation.json`, including empty shards. Keep the directories separate when downloading the artifacts into a final job. Put generated ID lists, caches and reports under `reports/` or outside the checkout so they cannot change the next job’s input fingerprint. Run the merge only after every shard succeeds.

```sh
bundle exec ruby-mutation-testing merge reports/shard-*/mutation.json \
  --reporters clear-text,json,html --output reports/combined --threshold 80
```

By default, the CLI interprets each 24-digit hexadecimal mutation ID as an integer. Its remainder modulo the number of shards, plus one, assigns the job. The assignment is stable for a fixed shard count, regardless of ordering. Shards automatically write JSON and defer dashboard uploads and score enforcement to `merge`. A shard that fails its original tests or encounters a runner error still fails the job.

For uneven workloads, [prepare a shared baseline](coverage.md#share-the-original-baseline-across-mutation-shards) once. Give every numbered job the same coverage report and original baseline. Add `--shard-strategy cost` only to the consumers. Keep the same resource templates and set each job’s environment for its numbered slot.

```sh
bundle exec ruby-mutation-testing run --runner rspec --static ignore \
  --coverage-file coverage/coverage.json --baseline-file reports/original.json \
  --shard "$INDEX/8" --shard-strategy cost --output "reports/shard-$INDEX"
```

Cost mode sums the saved durations of distinct covering tests, with a one-millisecond minimum per test. Uncertain sites use the full passing selection. Jobs assign expensive edits first to the least loaded slot, breaking ties by mutation ID and then slot number. A local baseline rerun never changes the assignment. The strategy does not filter tests. Fail-fast exits, worker startup and contention can change actual times. Merge and combine verify the baseline checksum and the assignment of every ID within each suite.

For a custom allocation, run `discover` once with the same source selection, extract `files.*.mutants[].id` and distribute the IDs across UTF-8 files, one ID per line. Replace `--shard "$INDEX/8"` with `--ids-file "reports/ids-$INDEX.txt"`. An empty file selects no mutations. Unknown and duplicate IDs fail. Each job must discover the same full selection before applying its list. Merge needs every selected ID exactly once.

Merge checks the commit (when present), Ruby and test inputs, selection, runtime options, coverage artifact and shard assignments. GitHub Actions run and attempt IDs are included when available. Elsewhere, set the same unique `RMT_RUN_ID` in all jobs of a run to keep retries separate. Use only trusted artifacts from successful jobs. The checks detect inconsistent inputs and incomplete results. They do not authenticate reports.

The combined score counts individual mutations across all jobs. A score below the configured minimum exits 1. Incomplete, incompatible, overlapping, pending or failed inputs exit 2.

## Combine RSpec and Minitest

Run each suite with its own tests, exclusions and [SimpleCov artifact](coverage.md). Use `--shard 1/1` for a single job so it records the full selection and defers the score gate. You can also split either suite across jobs as above. Give every job its own output directory.

```sh
bundle exec ruby-mutation-testing run --runner rspec --tests 'spec/**/*_spec.rb' \
  --mutate app/cart.rb --mutate app/shared.rb --static ignore --shard 1/1 \
  --coverage-file coverage/rspec/coverage.json --output reports/rspec
bundle exec ruby-mutation-testing run --runner minitest --tests 'test/**/*_test.rb' \
  --mutate app/log_filter.rb --mutate app/shared.rb --static ignore --shard 1/1 \
  --coverage-file coverage/minitest/coverage.json --output reports/minitest
bundle exec ruby-mutation-testing combine reports/rspec/mutation.json reports/minitest/mutation.json \
  --reporters clear-text,json,html --output reports/combined --threshold 80
```

Pass all original shard reports directly to `combine`. Each suite must be complete and pass the same checks as `merge`, which still requires a single runner. Use the same Git commit, Ruby and Rails versions, CI run and attempt for both suites. For changed files use the same `--pr` and `--diff-scope` on both runs. The resolved merge base must match. The two runners can use different shard counts and select disjoint or overlapping files.

The score covers the union of mutation IDs. A kill by either suite wins, followed by a timeout, a compile error, survival, no coverage and finally ignored. Only a test that ran can establish survival. Ignored or uncovered suites supply no verdict against a passing suite. The report combines test IDs and sums completed tests and their duration. It omits `coveredBy` when an applicable suite lacked measured coverage. Use the original reports to inspect individual attempts.

## Investigate repeated fallback failures

A per-test run can fall back to the full suite when it cannot identify the covering tests. If the same example kills mutations in at least two source files with the same nonempty failure message, the local report flags the group. It compares messages after trimming surrounding whitespace. Only non-static kills without a `coveredBy` field qualify. With `--no-bail`, each failure is matched to its own example.

The warning leaves every verdict, score and threshold unchanged. One example can legitimately exercise several files. Check for shared state or order dependence before drawing a conclusion. For sharded runs, look at `merge` or `combine`. Each runner is checked independently before combining verdicts.

Clear text shows the test ID and counts. Use `--verbose` for the message. In HTML, expand the group to see the failure, affected files and a list you can save for `--ids-file`. With the JSON reporter, extract the first group like this.

```sh
jq -er '.fallbackFailureClusters[0].mutationIds[]' reports/combined/mutation.json > reports/replay.txt &&
  bundle exec ruby-mutation-testing run --runner rspec --ids-file reports/replay.txt \
    --force --output reports/replay
```

Use the original runner, source selection and coverage settings. Replace the shard option with the ID list. If the original run used `--fast-first`, repeat with the default order to compare results. The JSON field is omitted when there are no groups.

## Reading the HTML report

Open the file in a browser. Select a file in the score table and use Tab to reach individual mutations. Press Enter or Space on a status to see its source link and available test IDs. Follow a source link to highlight the original line or a test link to see the test name and location. Browser Back returns to the mutation. The report omits coverage counts when the runner did not measure them. An explicit count of zero means no tests covered the mutation.

## Dashboard

Provide `STRYKER_DASHBOARD_API_KEY` via a CI secret in a trusted checkout. Set `--dashboard-project github.com/owner/repository`, `--dashboard-version main` and optionally `--dashboard-module billing`. GitHub Actions can supply defaults through GITHUB_REPOSITORY, GITHUB_HEAD_REF and GITHUB_REF_NAME. Add `--score-only` to upload only the numerical mutation score. For a custom HTTPS server, set both `--dashboard-url` and the environment variable `RMT_DASHBOARD_URL` to the same API base URL to authorize sending the key there. Redirects and failed uploads produce errors.

The dashboard reporter skips uploads when a mutation has a runtime error or remains pending. The command fails and retains the requested local reports for diagnosis.
