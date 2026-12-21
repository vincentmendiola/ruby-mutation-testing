# Mutation reports

Choose one or more reporters with `--reporters clear-text,progress,html,json`. The default is `clear-text,progress,html`. The score is the number killed or timed out divided by that count plus survivors and uncovered mutations. Ignored mutations and compile or runtime errors are excluded. With no valid mutations the score is N/A. A configured threshold fails and score-only uploads are rejected. Check the mutant count and error dispositions alongside the score. Use `--threshold 80` to fail below 80% before rounding. The high and low settings control terminal colors independently.

| Reporter | Output |
| --- | --- |
| clear-text | Per-file scores, undetected mutations and a summary. Use `--verbose` for detected and ignored mutations, `--log-tests` for test IDs, and `--max-tests-to-log` to cap each list. |
| progress | Rewrites a terminal counter. Falls back to new lines in CI. |
| progress-append-only | Prints one line per result, even in a terminal. |
| dots | Prints one character per result. A dot means killed, T timeout, S survived, E runtime error, N uncovered and a dash other dispositions. |
| html | A standalone, offline report at `reports/mutation/mutation.html` with expandable source listings. |
| json | The complete report at `reports/mutation/mutation.json`. |
| event-recorder | Numbered JSON files in `reports/mutation/events`. Use a fresh `--event-dir` per run to avoid stale files. |
| dashboard | Uploads to the Stryker dashboard by HTTPS PUT. Only runs when explicitly selected. |

Override the output directory with `--output` or choose individual paths with `--html-file` and `--json-file`. Use `--quiet` to suppress terminal reporters. Treat artifacts as source code. HTML, JSON and full dashboard reports include the project's source.

## Dashboard

Provide `STRYKER_DASHBOARD_API_KEY` via a CI secret in a trusted checkout. Set `--dashboard-project github.com/owner/repository`, `--dashboard-version main` and optionally `--dashboard-module billing`. GitHub Actions can supply defaults through GITHUB_REPOSITORY, GITHUB_HEAD_REF and GITHUB_REF_NAME. Add `--score-only` to upload only the numerical mutation score. For a custom HTTPS server, set both `--dashboard-url` and the environment variable `RMT_DASHBOARD_URL` to the same API base URL to authorize sending the key there. Redirects and failed uploads produce errors.
