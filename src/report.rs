use crate::options::Options;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env, fs,
    io::{self, IsTerminal, Write},
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    time::Instant,
};

fn mutants(file: &Value) -> &[Value] {
    file["mutants"].as_array().map_or(&[], Vec::as_slice)
}

fn percentage<'a>(items: impl Iterator<Item = &'a Value>) -> Option<f64> {
    let mut detected = 0;
    let mut missed = 0;
    for item in items {
        match item["status"].as_str() {
            Some("Killed" | "Timeout") => detected += 1,
            Some("Survived" | "NoCoverage") => missed += 1,
            _ => {}
        }
    }
    if detected + missed == 0 {
        return None;
    }
    Some(100.0 * detected as f64 / (detected + missed) as f64)
}

pub fn score(report: &Value) -> Option<f64> {
    percentage(
        report["files"]
            .as_object()
            .into_iter()
            .flat_map(|files| files.values())
            .flat_map(mutants),
    )
}

fn save(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(data.as_ref())?;
    temp.persist(path)
        .with_context(|| format!("Writing {}", path.display()))?;
    Ok(())
}

pub fn event(o: &Options, index: usize, name: &str, payload: &Value) -> Result<()> {
    if o.reporter("event-recorder") {
        let dir = o
            .event_dir
            .clone()
            .unwrap_or_else(|| o.output.join("events"));
        save(
            &dir.join(format!("{index:05}-{name}.json")),
            serde_json::to_vec(payload)?,
        )?;
    }
    Ok(())
}

#[derive(Debug)]
struct Active {
    since: Instant,
    phase: &'static str,
    file: Arc<str>,
    line: usize,
    confirming: bool,
    attempt: Option<(std::path::PathBuf, usize)>,
}

impl Active {
    fn examples(&self) -> String {
        let Some((path, total)) = &self.attempt else {
            return String::new();
        };
        let snapshot = crate::process::example_progress(path).unwrap_or_default();
        let state = if let (Some(example), Some(start)) = (snapshot.example, snapshot.started_ms) {
            let mut label = if crate::process::safe_example(&example) {
                example
            } else {
                "running".into()
            };
            // Match Ruby's CLOCK_MONOTONIC across processes, independent of wall-clock changes.
            let mut now = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: now is writable for the duration of clock_gettime.
            if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } == 0 {
                let ms = now.tv_sec as u64 * 1000 + now.tv_nsec as u64 / 1_000_000;
                let elapsed = ms.saturating_sub(start) as f64 / 1000.0;
                label.push_str(&format!(" example_elapsed={elapsed:.1}s"));
            }
            label
        } else if snapshot.sequence == 0 {
            "startup".into()
        } else if snapshot.bailed || snapshot.sequence >= *total {
            "teardown".into()
        } else {
            "between".into()
        };
        format!(" examples={}/{total} example={state}", snapshot.completed)
    }
}

pub fn eta(seconds: f64, done: usize, remaining: Option<usize>) -> String {
    match remaining {
        Some(0) => "0s".into(),
        Some(n) if done > 0 => {
            format!("{:.0}s", (seconds * n as f64 / done as f64).ceil())
        }
        _ => "?".into(),
    }
}

fn mutation_eta(start: Option<(Instant, usize)>, completed: usize, total: usize) -> String {
    let (seconds, done) = start.map_or((0., 0), |(time, skipped)| {
        (time.elapsed().as_secs_f64(), completed - skipped)
    });
    eta(seconds, done, Some(total - completed))
}

// One clock per shard. The oldest active job stays visible even while other
// workers finish a stream of shorter mutations.
#[derive(Debug)]
pub struct Compact {
    shard: String,
    started: Instant,
    pub mutation_start: Option<(Instant, usize)>,
    total: usize,
    completed: usize,
    counts: BTreeMap<String, usize>,
    active: BTreeMap<usize, Active>,
    pub baseline: Option<crate::process::BaselineProgress>,
    baseline_only: Option<&'static str>,
    pub baseline_tests: usize,
}

impl Compact {
    pub fn new(o: &Options, total: usize) -> Self {
        Self {
            shard: o.shard.as_deref().unwrap_or("1/1").to_owned(),
            started: Instant::now(),
            mutation_start: None,
            total,
            completed: 0,
            counts: BTreeMap::new(),
            active: BTreeMap::new(),
            baseline: None,
            baseline_only: if o.prepare_baseline.is_some() {
                Some("prepare-baseline")
            } else if o.dry_run_only {
                Some("dry-run-only")
            } else {
                None
            },
            baseline_tests: 0,
        }
    }

    pub fn begin(
        &mut self,
        id: usize,
        site: &crate::project::Site,
        phase: &'static str,
        confirming: bool,
    ) {
        self.active.insert(
            id,
            Active {
                since: Instant::now(),
                phase,
                file: site.path.clone(),
                line: site.line,
                confirming,
                attempt: None,
            },
        );
    }

    pub fn attempt(&mut self, id: usize, path: std::path::PathBuf, total: usize) {
        if let Some(job) = self.active.get_mut(&id) {
            job.attempt = Some((path, total));
        }
    }

    pub fn end(&mut self, id: usize) {
        self.active.remove(&id);
    }

    pub fn failed(&mut self, id: usize) -> io::Result<()> {
        let mut phase = format!("failure worker={id}");
        if let Some(job) = self.active.remove(&id) {
            phase.push_str(&format!(
                " current={}:{}",
                job.file.escape_default(),
                job.line
            ));
        }
        self.print(&phase)
    }

    pub fn heartbeat(&mut self) -> io::Result<()> {
        if let Some(base) = &mut self.baseline {
            let (completed, count, last, eta) = base.snapshot(None);
            let phase = format!(
                "baseline {} tests={completed}/{count}{last} eta={eta}",
                base.label
            );
            return self.print(&phase);
        }
        let phase = if let Some((worker, job)) = self.active.iter().min_by_key(|(_, job)| job.since)
        {
            let confirmation = if job.confirming { "full-suite" } else { "no" };
            format!(
                "{} worker={worker} current={}:{} active={:.1}s confirmation={confirmation}{}",
                job.phase,
                job.file.escape_default(),
                job.line,
                job.since.elapsed().as_secs_f64(),
                job.examples()
            )
        } else {
            "preparing".into()
        };
        self.print(&format!(
            "{phase} eta={}",
            mutation_eta(self.mutation_start, self.completed, self.total)
        ))
    }

    pub fn summary(&self, passed: bool) -> io::Result<()> {
        let phase = self.baseline_only.unwrap_or("summary");
        let outcome = if passed { "passed" } else { "failed" };
        let mut label = format!("{phase} outcome={outcome}");
        if passed && self.baseline_only.is_some() {
            label.push_str(&format!(" tests={0}/{0}", self.baseline_tests));
        }
        self.print(&label)
    }

    fn print(&self, phase: &str) -> io::Result<()> {
        use std::fmt::Write;
        let mut line = format!(
            "shard {} phase={phase} elapsed={:.1}s mutations={}",
            self.shard,
            self.started.elapsed().as_secs_f64(),
            if self.baseline.is_some() {
                "pending".to_owned()
            } else if self.baseline_only.is_some() {
                "not-run".to_owned()
            } else {
                format!("{}/{}", self.completed, self.total)
            }
        );
        for (status, count) in &self.counts {
            write!(line, " {status}={count}").unwrap();
        }
        crate::stderr_line(line)
    }
}

fn inline_progress(o: &Options) -> bool {
    o.shard.is_none()
        && o.reporter("progress")
        && !o.reporter("progress-append-only")
        && io::stderr().is_terminal()
}

pub fn progress(
    o: &Options,
    file: &str,
    mutant: &Value,
    completed: usize,
    total: usize,
    start: Option<(Instant, usize)>,
) -> Result<()> {
    if o.reporter("event-recorder") {
        let mut payload = mutant.clone();
        payload["fileName"] = json!(file);
        event(o, completed + 1, "onMutantTested", &payload)?;
    }
    if o.quiet {
        return Ok(());
    }
    let status = mutant["status"].as_str().unwrap_or_default();
    if let Some(compact) = &o.compact {
        let mut state = compact.lock().unwrap();
        state.completed = completed;
        *state.counts.entry(status.to_owned()).or_default() += 1;
        if matches!(status, "Timeout" | "CompileError" | "RuntimeError") {
            let line = &mutant["location"]["start"]["line"];
            let example = mutant["timedOutTest"]
                .as_str()
                .map_or_else(String::new, |id| {
                    format!(" example={}", id.escape_default())
                });
            let deadline = match (
                mutant["timeoutDeadline"].as_str(),
                mutant["timeoutLimitMs"].as_u64(),
                mutant["elapsed"].as_u64(),
            ) {
                (Some(kind @ ("example" | "mutation")), Some(limit), Some(elapsed))
                    if status == "Timeout" =>
                {
                    format!(" deadline={kind} limit_ms={limit} attempt_elapsed_ms={elapsed}")
                }
                _ => String::new(),
            };
            state.print(&format!(
                "failure status={status} current={}:{line}{example}{deadline}",
                file.escape_default()
            ))?;
        }
        return Ok(());
    }
    if o.reporter("dots") {
        eprint!(
            "{}",
            match status {
                "Killed" => ".",
                "Timeout" => "T",
                "Survived" => "S",
                "RuntimeError" => "E",
                "NoCoverage" => "N",
                _ => "-",
            }
        );
    }
    if inline_progress(o) {
        eprint!(
            "\r[{completed}/{total}] mutations tested eta={}\x1b[K",
            mutation_eta(start, completed, total)
        );
    } else if o.reporter("progress") || o.reporter("progress-append-only") {
        let prefix = o
            .shard
            .as_ref()
            .map_or_else(String::new, |s| format!("shard {s} "));
        crate::stderr_line(format!(
            "{prefix}[{completed}/{total}] {status} {} eta={}",
            file.escape_default(),
            mutation_eta(start, completed, total)
        ))?;
    }
    Ok(())
}

fn dashboard(o: &Options, report: &Value, value: Option<f64>) -> Result<()> {
    ensure!(
        !o.score_only || value.is_some(),
        "Cannot upload a score without valid mutations"
    );
    let project = o
        .dashboard_project
        .clone()
        .or_else(|| {
            env::var("GITHUB_REPOSITORY")
                .ok()
                .map(|r| format!("github.com/{r}"))
        })
        .context("Specify --dashboard-project")?;
    let version = o
        .dashboard_version
        .clone()
        .or_else(|| env::var("GITHUB_HEAD_REF").ok().filter(|s| !s.is_empty()))
        .or_else(|| env::var("GITHUB_REF_NAME").ok())
        .context("Specify --dashboard-version")?;
    let mut cmd = Command::new("ruby");
    cmd.args([
        "-e",
        include_str!("dashboard.rb"),
        "--",
        &o.dashboard_url,
        &project,
        &version,
    ]);
    if let Some(module) = &o.dashboard_module {
        cmd.arg(module);
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let payload = if o.score_only {
        &json!({"mutationScore":value})
    } else {
        report
    };
    let write = serde_json::to_writer(child.stdin.take().unwrap(), payload);
    ensure!(child.wait()?.success(), "Dashboard upload failed");
    write?;
    Ok(())
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn details(m: &Value) -> String {
    let start = &m["location"]["start"];
    format!(
        "{}:{} {} {} → {} {}",
        start["line"],
        start["column"],
        m["status"].as_str().unwrap_or_default(),
        m["mutatorName"].as_str().unwrap_or_default(),
        m["replacement"],
        m["statusReason"].as_str().unwrap_or_default()
    )
}

fn label(n: Option<f64>) -> String {
    n.map_or_else(|| "N/A".to_owned(), |v| format!("{v:.2}%"))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackCluster {
    test_id: String,
    message: String,
    files: Vec<String>,
    mutation_ids: Vec<String>,
}

impl FallbackCluster {
    fn summary(&self) -> String {
        format!(
            "{} killed {} mutations across {} files with the same failure and no recorded covering tests",
            self.test_id,
            self.mutation_ids.len(),
            self.files.len(),
        )
    }
}

pub fn fallback_clusters<'a>(
    config: &Value,
    files: impl IntoIterator<Item = (&'a String, &'a Value)>,
) -> Vec<FallbackCluster> {
    if config["coverage"] != "per-test" || config.get("shard").is_some() {
        return vec![];
    }
    let mut groups = BTreeMap::new();
    for (path, file) in files {
        for m in mutants(file) {
            if m["status"] != "Killed" || m["static"] == true || m.get("coveredBy").is_some() {
                continue;
            }
            let (Some(id), Some(killers)) = (m["id"].as_str(), m["killedBy"].as_array()) else {
                continue;
            };
            for test in killers.iter().filter_map(Value::as_str) {
                let reason = if killers.len() == 1 {
                    &m["statusReason"]
                } else {
                    &m["failureMessages"][test]
                };
                if let Some(message) = reason.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let (paths, ids) = groups
                        .entry((test, message))
                        .or_insert_with(|| (BTreeSet::new(), BTreeSet::new()));
                    paths.insert(path);
                    ids.insert(id);
                }
            }
        }
    }
    let mut clusters = Vec::new();
    for ((test, message), (paths, ids)) in groups {
        if paths.len() > 1 {
            clusters.push(FallbackCluster {
                test_id: test.to_owned(),
                message: message.to_owned(),
                files: paths.into_iter().cloned().collect(),
                mutation_ids: ids.into_iter().map(str::to_owned).collect(),
            });
        }
    }
    clusters
}

fn html_report(report: &Value, title: &str, clusters: &[FallbackCluster]) -> String {
    let mut page = format!(
        r##"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title><style>
body{{font:1rem/1.6 system-ui;margin:4% auto;max-width:70rem;padding:1rem;color:#172638;overflow-wrap:anywhere}}
a{{color:#124f94}}a:focus-visible,summary:focus-visible{{outline:3px solid #924800;outline-offset:3px}}
table{{border-collapse:collapse;width:100%}}th,td{{text-align:left;padding:.4em;border-bottom:1px solid #ccc}}
summary{{cursor:pointer;font-weight:bold}}details{{padding:.6rem;border-bottom:1px solid #ccc}}
pre{{white-space:pre-wrap;overflow-wrap:anywhere;background:#f1f5fa;padding:1em}}
pre span{{display:block}}:target{{background:#fff1a8;scroll-margin-top:4rem}}
</style><main><h1 id="scores">{title}</h1>
<table><caption>Scores by file</caption><thead><tr><th scope="col">File</th><th scope="col">Score</th><th scope="col">Mutants</th></tr></thead><tbody>"##
    );
    let mut tests = std::collections::HashMap::new();
    let mut index = String::new();
    for (path, file) in report["testFiles"].as_object().into_iter().flatten() {
        for test in file["tests"].as_array().into_iter().flatten() {
            let Some(id) = test["id"].as_str() else {
                continue;
            };
            let n = tests.len();
            tests.insert(id, n);
            let mut name = html_escape(test["name"].as_str().unwrap_or(id));
            if let Some(status) = test["status"].as_str() {
                name.push_str(&format!(" ({})", html_escape(status)));
            }
            let line = test["location"]["start"]["line"]
                .as_u64()
                .map_or(String::new(), |l| format!(":{l}"));
            index.push_str(&format!(
                "<li id=\"test-{n}\" tabindex=\"-1\"><strong>{name}</strong> · {}{line} · {}</li>",
                html_escape(path),
                html_escape(id)
            ));
        }
    }
    let mut sections = String::new();
    for (n, (path, file)) in report["files"]
        .as_object()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let items = mutants(file);
        let path = html_escape(path);
        page.push_str(&format!(r##"<tr><th scope="row"><a href="#file-{n}">{path}</a></th><td>{}</td><td>{}</td></tr>"##,label(percentage(items.iter())),items.len()));
        sections.push_str(&format!(r##"<section><h2 id="file-{n}" tabindex="-1">{path}</h2><a href="#scores">Back to scores</a>"##));
        for m in items {
            sections.push_str(&format!(
                "<details><summary>{}</summary>",
                html_escape(&details(m))
            ));
            if let Some(line) = m["location"]["start"]["line"].as_u64() {
                sections.push_str(&format!(
                    r##"<a href="#source-{n}-{line}">View source line {line}</a>"##
                ));
            }
            for (key, heading) in [("coveredBy", "Covered by"), ("killedBy", "Killed by")] {
                let Some(ids) = m[key].as_array() else {
                    continue;
                };
                sections.push_str(&format!("<p>{heading} ({})</p>", ids.len()));
                if ids.is_empty() {
                    continue;
                }
                sections.push_str("<ul>");
                for id in ids.iter().filter_map(Value::as_str) {
                    let text = html_escape(id);
                    if let Some(i) = tests.get(id) {
                        sections.push_str(&format!(r##"<li><a href="#test-{i}">{text}</a></li>"##));
                    } else {
                        sections.push_str(&format!("<li>{text}</li>"));
                    }
                }
                sections.push_str("</ul>");
            }
            sections.push_str("</details>");
        }
        sections.push_str("<h3>Source</h3><pre>");
        for (i, line) in file["source"]
            .as_str()
            .unwrap_or_default()
            .lines()
            .enumerate()
        {
            let l = i + 1;
            sections.push_str(&format!(
                r#"<span id="source-{n}-{l}" tabindex="-1">{l:4}  {}</span>"#,
                html_escape(line)
            ));
        }
        sections.push_str("</pre></section>");
    }
    page.push_str("</tbody></table>");
    if !clusters.is_empty() {
        page.push_str("<h2>Repeated fallback failures</h2><p>Check for order dependence or shared state. Scores are unchanged.</p>");
        for cluster in clusters {
            page.push_str(&format!(
                "<details><summary>{}</summary><pre>{}</pre><pre>{}</pre><p>Save these IDs for <code>run --ids-file</code></p><pre>{}</pre></details>",
                html_escape(&cluster.summary()),
                html_escape(&cluster.message),
                html_escape(&cluster.files.join("\n")),
                html_escape(&cluster.mutation_ids.join("\n")),
            ));
        }
    }
    page.push_str(&sections);
    if !tests.is_empty() {
        page.push_str("<h2>Tests</h2><ol>");
        page.push_str(&index);
        page.push_str("</ol>");
    }
    page.push_str(r##"<a href="#scores">Back to scores</a></main></html>"##);
    page
}

pub fn completed_id(m: &Value) -> Result<&str> {
    let id = m["id"].as_str().context("Missing mutation ID")?;
    ensure!(
        matches!(
            m["status"].as_str(),
            Some("Killed" | "Survived" | "NoCoverage" | "Timeout" | "CompileError" | "Ignored")
        ),
        "Failed, pending or invalid mutation {id}"
    );
    Ok(id)
}

pub fn read_report(path: &Path, template: &Value) -> Result<Value> {
    let file = fs::File::open(path).with_context(|| path.display().to_string())?;
    let part: Value = serde_json::from_reader(io::BufReader::new(file))
        .with_context(|| format!("Invalid report {}", path.display()))?;
    ensure!(
        part["schemaVersion"] == template["schemaVersion"]
            && part["framework"] == template["framework"],
        "Incompatible report version"
    );
    ensure!(
        part.get("partial").is_none() && part.get("testPaths").is_none(),
        "Expected completed results, not a partial or discovery report"
    );
    Ok(part)
}

pub fn score_saved(mut o: Options) -> Result<bool> {
    let [path] = o.inputs.as_slice() else {
        anyhow::bail!("score requires exactly one completed JSON report");
    };
    let report = read_report(path, &crate::document(&o, &[], &[]))?;
    ensure!(
        report["config"].is_object() && report["config"].get("shard").is_none(),
        "Use merge or combine before scoring shards"
    );
    let mut seen = HashSet::new();
    for file in report["files"]
        .as_object()
        .context("Missing report files")?
        .values()
    {
        for m in file["mutants"].as_array().context("Missing mutants")? {
            let id = completed_id(m)?;
            ensure!(seen.insert(id), "Duplicate mutation {id}");
        }
    }
    // Rescoring must never overwrite the input or repeat a dashboard upload.
    o.reporters = vec!["clear-text".into()];
    o.hide_score_table = true;
    o.hide_mutants = true;
    finish(&o, &report)
}

fn changed_score(o: &Options, report: &Value) -> Result<Option<f64>> {
    let base = o
        .changed_base
        .as_deref()
        .or(o.pr.as_deref())
        .context("Missing change base")?;
    let (changes, sites) = crate::project::changed_sites(o, base, &report["config"])?;
    for group in sites.chunk_by(|a, b| a.path == b.path) {
        let path = group[0].path.as_ref();
        let file = &report["files"][path];
        let by_id: HashMap<_, _> = mutants(file).iter().map(|m| (&m["id"], m)).collect();
        for site in group {
            let id = &site.record["id"];
            let m = by_id
                .get(id)
                .with_context(|| format!("Missing changed mutation {id} in {path}"))?;
            // A baseline can identify a load-time edit that looked dynamic at discovery.
            ensure!(
                ["location", "mutatorName", "replacement"]
                    .iter()
                    .all(|key| m[*key] == site.record[*key]),
                "Inconsistent changed mutation {id} in {path}"
            );
        }
    }
    // Use every final verdict once, including edits retained only by one
    // runner's exclusions or ignore plugin.
    let mut results = Vec::new();
    for (path, hunks) in changes {
        let Some(file) = report["files"].get(&path) else {
            continue;
        };
        ensure!(
            !Path::new(&path).is_symlink() && file["source"] == fs::read_to_string(&path)?,
            "Stale changed source for {path}"
        );
        for m in mutants(file) {
            let location = &m["location"];
            let position = |field: &Value| {
                field
                    .as_u64()
                    .filter(|n| *n > 0)
                    .map(|n| n as usize)
                    .context("Invalid mutation location")
            };
            let start = position(&location["start"]["line"])?;
            let end = position(&location["end"]["line"])?;
            let column = position(&location["end"]["column"])?;
            if crate::project::overlaps(&hunks, start, (end, column - 1)) {
                results.push(m);
            }
        }
    }
    Ok(percentage(results.into_iter()))
}

fn meets(value: Option<f64>, threshold: Option<f64>) -> bool {
    threshold.is_none_or(|minimum| value.is_some_and(|score| score >= minimum))
}

pub fn finish(o: &Options, report: &Value) -> Result<bool> {
    let clusters = fallback_clusters(
        &report["config"],
        report["files"].as_object().into_iter().flatten(),
    );
    finish_with_clusters(o, report, &clusters)
}

pub fn finish_with_clusters(
    o: &Options,
    report: &Value,
    clusters: &[FallbackCluster],
) -> Result<bool> {
    let files = report["files"]
        .as_object()
        .context("Missing report files")?;
    let value = score(report);
    if !o.quiet && (o.reporter("dots") || inline_progress(o)) {
        eprintln!();
    }
    if o.reporter("json") {
        #[derive(serde::Serialize)]
        struct LocalReport<'a> {
            #[serde(flatten)]
            report: &'a Value,
            #[serde(
                rename = "fallbackFailureClusters",
                skip_serializing_if = "<[_]>::is_empty"
            )]
            clusters: &'a [FallbackCluster],
        }
        save(
            &o.json_file
                .clone()
                .unwrap_or_else(|| o.output.join("mutation.json")),
            serde_json::to_vec_pretty(&LocalReport { report, clusters })?,
        )?;
    }
    let count = files.values().map(|f| mutants(f).len()).sum::<usize>();
    event(o, count + 2, "onMutationTestReportReady", report)?;
    let mut passed = meets(value, o.threshold);
    let mut title = format!("Mutation score {} · {count} mutants", label(value));
    if let Some(minimum) = o.changed_threshold {
        let changed = changed_score(o, report)?;
        let summary = format!("Changed-line score {} (minimum {minimum}%)", label(changed));
        if !o.quiet && !o.reporter("clear-text") {
            eprintln!("{summary}");
        }
        title.push_str(&format!(" · {summary}"));
        if changed.is_some() {
            passed &= meets(changed, Some(minimum));
        }
    }
    let text = o.reporter("clear-text") && !o.quiet;
    let html = o.reporter("html");
    if text || html {
        if text {
            for (path, file) in files {
                let items = mutants(file);
                let pct = percentage(items.iter());
                if !(o.skip_full && pct == Some(100.)) {
                    if !o.hide_score_table {
                        println!(
                            "{:>7}  {}  {}",
                            label(pct),
                            items.len(),
                            path.escape_default()
                        );
                    }
                    if !o.hide_mutants {
                        for m in items {
                            if !o.verbose
                                && matches!(
                                    m["status"].as_str(),
                                    Some("Killed" | "Timeout" | "Ignored")
                                )
                            {
                                continue;
                            }
                            println!("  {}:{}", path.escape_default(), details(m).escape_debug());
                            if !o.hide_tests && o.log_tests {
                                for key in ["coveredBy", "killedBy"] {
                                    if let Some(ids) = m[key].as_array() {
                                        println!(
                                            "    {key}: {}",
                                            json!(&ids[..ids.len().min(o.max_tests_to_log)])
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !clusters.is_empty() && !o.hide_tests && !o.hide_mutants {
                println!("Repeated fallback failures (scores unchanged)");
                for cluster in clusters {
                    println!("  {}", cluster.summary().escape_debug());
                    if o.verbose {
                        println!("    {}", cluster.message.escape_debug());
                    }
                }
            }
            let color = if value.is_none() {
                0
            } else if value >= Some(f64::from(o.high)) {
                32
            } else if value >= Some(f64::from(o.low)) {
                33
            } else {
                31
            };
            let icon = if !o.emojis || value.is_none() {
                ""
            } else if passed {
                "✅ "
            } else {
                "❌ "
            };
            if !o.no_color && io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none() {
                println!("\x1b[{color}m{icon}{title}\x1b[0m");
            } else {
                println!("{icon}{title}");
            }
        }
        if html {
            save(
                &o.html_file
                    .clone()
                    .unwrap_or_else(|| o.output.join("mutation.html")),
                html_report(report, &title, clusters),
            )?;
        }
    }
    // Compilation and score gates apply to the full selection. The engine
    // still propagates runner failures after writing diagnostics.
    if o.partition.is_some() {
        return Ok(true);
    }
    // Keep diagnostic reports for an invalid run without treating it as a
    // successful report-only job or publishing a score to the dashboard.
    ensure!(
        value.is_some()
            || !files
                .values()
                .flat_map(mutants)
                .any(|m| m["status"] == "CompileError"),
        "No valid mutations. Check compilation errors in the report."
    );
    if report["config"]["diffScope"] == "files" && files.is_empty() {
        return Ok(true);
    }
    if o.reporter("dashboard") {
        if files
            .values()
            .flat_map(mutants)
            .any(|m| matches!(m["status"].as_str(), Some("RuntimeError" | "Pending")))
        {
            return Ok(false);
        }
        dashboard(o, report, value)?;
    }
    Ok(passed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn html_links_are_generated_from_positions_and_escape_project_data() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut o = Options::try_parse_from([
            "rmt",
            "--reporters",
            "html",
            "--quiet",
            "--threshold",
            "75",
        ])?;
        o.output = temp.path().to_owned();
        let report = json!({
            "testFiles":{"test/<example>.rb":{"tests":[{"id":"test<&>","name":"<script>","location":{"start":{"line":8}}}]}},
            "files":{"<file>.rb":{"source":"<script>\nfoo && bar","mutants":[
                {"status":"Killed","location":{"start":{"line":2,"column":1}},"killedBy":["test<&>"]},
                {"status":"Killed"},{"status":"Timeout"},{"status":"Survived"}
            ]}}
        });
        assert!(finish(&o, &report)?);
        let page = fs::read_to_string(o.output.join("mutation.html"))?;
        for expected in [
            "75.00%",
            "&lt;file&gt;.rb",
            "foo &amp;&amp; bar",
            "test/&lt;example&gt;.rb:8",
            "test&lt;&amp;&gt;",
            "Survived",
        ] {
            assert!(page.contains(expected), "{expected}");
        }
        assert!(!page.contains("<script>") && !page.contains("Covered by"));
        for id in ["file-0", "source-0-2", "test-0"] {
            assert!(page.contains(&format!("href=\"#{id}\"")));
            assert!(page.contains(&format!("id=\"{id}\" tabindex=\"-1\"")));
        }
        o.threshold = Some(75.01);
        assert!(!finish(&o, &report)?);
        Ok(())
    }

    #[test]
    fn eta_uses_only_dispatched_work() {
        assert_eq!(eta(5., 2, Some(3)), "8s");
        assert_eq!(eta(5., 2, None), "?");
        assert_eq!(mutation_eta(None, 8, 10), "?");
        let start = Some((Instant::now(), 8));
        assert_eq!(mutation_eta(start, 8, 10), "?");
        assert_eq!(mutation_eta(start, 10, 10), "0s");
    }

    #[test]
    fn compare_before_rounding_a_score_for_display() {
        let killed = json!({"status":"Killed"});
        let missed = json!({"status":"NoCoverage"});
        for (hits, total, pass) in [(3, 4, true), (7499, 9999, false)] {
            let value = percentage((0..total).map(|i| if i < hits { &killed } else { &missed }));
            assert_eq!(label(value), "75.00%");
            assert_eq!(meets(value, Some(75.)), pass);
        }
    }

    #[test]
    fn repeated_failures_require_unattributed_kills_across_files() {
        let kill =
            json!({"id":"1", "status":"Killed", "killedBy":["example"], "statusReason":"failure"});
        let mut report = json!({"coverage":"per-test", "files":{
            "a.rb":{"mutants":[kill, {"id":"2","status":"Killed","killedBy":["example"],"statusReason":"failure"}]},
            "b.rb":{"mutants":[kill]}
        }});
        let count = |r: &Value| fallback_clusters(r, r["files"].as_object().unwrap()).len();
        for (field, value) in [
            ("coveredBy", json!(["example"])),
            ("coveredBy", json!([])),
            ("static", json!(true)),
            ("killedBy", json!(["different"])),
            ("statusReason", json!("other failure")),
            ("status", json!("Survived")),
        ] {
            let mut other = kill.clone();
            other["id"] = json!("3");
            other[field] = value;
            report["files"]["b.rb"]["mutants"][0] = other;
            assert_eq!(count(&report), 0, "{field}");
        }
        report["files"]["b.rb"]["mutants"][0]["status"] = json!("Killed");
        assert_eq!(count(&report), 1);
        for mode in ["all", "off"] {
            report["coverage"] = json!(mode);
            assert_eq!(count(&report), 0);
        }
    }

    #[test]
    fn threshold_and_reporters_use_the_same_mutants() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut o = Options::try_parse_from([
            "rmt",
            "--reporters",
            "json,html,event-recorder",
            "--threshold",
            "50",
        ])?;
        o.output = temp.path().to_owned();
        let items: Vec<_> = [
            "Killed",
            "Timeout",
            "Survived",
            "NoCoverage",
            "Ignored",
            "CompileError",
            "RuntimeError",
        ]
        .iter()
        .enumerate()
        .map(|(i, status)| json!({"id":i,"status":status,"replacement":"</code><script>"}))
        .collect();
        let report = json!({"files":{"a.rb":{"source":"<script>","mutants":items}}});
        progress(&o, "a.rb", &items[0], 1, items.len(), None)?;
        assert!(finish(&o, &report)?);
        assert_eq!(score(&report), Some(50.));
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(o.output.join("mutation.json"))?)?,
            report
        );
        let html = fs::read_to_string(o.output.join("mutation.html"))?;
        assert!(html.contains("&lt;script&gt;") && !html.contains("<script>"));
        assert!(o.output.join("events/00002-onMutantTested.json").exists());
        assert!(
            o.output
                .join("events/00009-onMutationTestReportReady.json")
                .exists()
        );
        o.reporters.push("dashboard".into());
        for score_only in [false, true] {
            o.score_only = score_only;
            assert!(!finish(&o, &report)?);
        }
        o.reporters.pop();
        o.threshold = Some(50.01);
        assert!(!finish(&o, &report)?);
        let empty = json!({"files":{"b.rb":{"mutants":[{"status":"Ignored"}]}}});
        assert_eq!(score(&empty), None);
        assert!(!finish(&o, &empty)?);
        assert!(fs::read_to_string(o.output.join("mutation.html"))?.contains("Mutation score N/A"));
        o.threshold = None;
        assert!(finish(&o, &empty)?);
        Ok(())
    }
}
