//! The SimpleCov manifest is checked independently before this optional fast path.
use crate::{engine::original, options::Options, process::Worker, project::Project};
use anyhow::{Context, Result, ensure};
use ruby_mutation_testing::{
    Test,
    coverage::{Branch, Coverage, Startup},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::Path,
    time::Duration,
};

#[derive(Deserialize)]
struct Envelope {
    sha256: String,
    payload: String,
}

#[derive(Deserialize)]
struct Export {
    coverage_sha256: String,
    manifest_sha256: String,
    workers: Vec<Producer>,
}

#[derive(Deserialize)]
struct Producer {
    command_name: String,
    selection_guard: Option<String>,
    files: Vec<String>,
    commit: String,
    run_id: String,
    attempt: String,
    runtime: String,
    #[serde(default)]
    view_coverage: bool,
    exclude_test: Vec<String>,
    exclude_tag: Vec<String>,
    resultset_sha256: String,
    branches: HashMap<String, Vec<Branch>>,
    tests: Vec<Value>,
    elapsed_ms: u64,
    startup: Startup,
}

fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn evidence(o: &Options, path: &Path) -> Result<Vec<Producer>> {
    let envelope: Envelope =
        serde_json::from_slice(&fs::read(path).context("missing")?).context("invalid")?;
    ensure!(
        sha256(envelope.payload.as_bytes()) == envelope.sha256,
        "checksum"
    );
    let export: Export = serde_json::from_str(&envelope.payload).context("incomplete")?;
    let manifest = fs::read(o.coverage_manifest.as_ref().context("manifest")?)?;
    let report = Coverage::report_path(o.coverage_file.as_deref().context("report")?);
    ensure!(
        export.manifest_sha256 == sha256(&manifest)
            && export.coverage_sha256 == sha256(&fs::read(report)?),
        "artifacts"
    );
    let manifest: Value = serde_json::from_slice(&manifest)?;
    let prefix = if env::var_os("RMT_RUN_ID").is_some() {
        "RMT"
    } else {
        "GITHUB"
    };
    let run = env::var(format!("{prefix}_RUN_ID")).context("run")?;
    let attempt = env::var(format!("{prefix}_RUN_ATTEMPT")).context("attempt")?;
    ensure!(
        manifest["runner"].as_str() == o.runner.as_deref()
            && manifest["run_id"] == format!("{run}-{attempt}"),
        "run"
    );
    let mut expected: HashSet<String> = serde_json::from_value(manifest["expected"].clone())?;
    let mut tags = o.exclude_tag.clone();
    let mut ids = o.exclude_test.clone();
    tags.sort();
    ids.sort();
    for producer in &export.workers {
        ensure!(!o.cover_views || producer.view_coverage, "view-coverage");
        ensure!(
            expected.remove(&producer.command_name) && !producer.tests.is_empty(),
            "workers"
        );
        ensure!(
            producer.run_id == run
                && producer.attempt == attempt
                && Some(&producer.commit) == o.commit.as_ref(),
            "provenance"
        );
        ensure!(
            producer.exclude_tag == tags && producer.exclude_test == ids,
            "exclusions"
        );
        ensure!(
            producer.resultset_sha256.len() == 64
                && producer
                    .resultset_sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit()),
            "counters"
        );
    }
    ensure!(expected.is_empty() && !export.workers.is_empty(), "workers");
    Ok(export.workers)
}

// Keep an intact prefix from one CI process. Dropping an earlier example can
// remove state needed by a later one, even if the full CI suite passed.
fn prefix_worker(workers: &[Producer], request: &Value) -> Result<usize> {
    let files: Vec<String> = serde_json::from_value(request["files"].clone())?;
    let index = workers
        .iter()
        .position(|w| w.files == files)
        .context("worker-files")?;
    let mut paths = HashSet::new();
    ensure!(
        workers
            .iter()
            .flat_map(|w| &w.files)
            .all(|f| paths.insert(f)),
        "worker-files"
    );
    check_guard(workers[index].selection_guard.as_deref())?;
    Ok(index)
}

fn check_guard(guard: Option<&str>) -> Result<()> {
    match guard {
        Some("defined") => Ok(()),
        Some("suite-hooks") => anyhow::bail!("suite-hooks"),
        Some("context-hooks") => anyhow::bail!("context-hooks"),
        Some("order") => anyhow::bail!("order"),
        _ => anyhow::bail!("selection-metadata"),
    }
}

fn select_prefix(
    mut passes: Vec<super::Evidence>,
    index: usize,
    sites: &HashSet<&str>,
    discovery: &[Test],
    locations: &Value,
) -> Result<super::Evidence> {
    let wanted: HashSet<String> = serde_json::from_value(locations.clone())?;
    let mut ids = HashSet::new();
    let mut remaining = wanted.clone();
    let boot = &passes[index].2;
    for (worker, (tests, _, startup)) in passes.iter().enumerate() {
        ensure!(
            sites.iter().all(|path| boot.agrees(startup, path)),
            "startup"
        );
        for (n, test) in tests.iter().enumerate() {
            ensure!(ids.insert(&test.id), "duplicate");
            ensure!(
                matches!(test.status.as_str(), "passed" | "skipped" | "excluded"),
                "outcomes"
            );
            let location = format!("{}:{}", test.file, test.line);
            if wanted.contains(&location) {
                ensure!(
                    worker == index && crate::engine::rspec_path(&test.id) == Some(&test.file),
                    "shared-examples"
                );
                ensure!(discovery.get(n).is_some_and(|d| d.id == test.id), "order");
                ensure!(test.status != "excluded", "exclusions");
                remaining.remove(&location);
            } else {
                ensure!(worker != index || n >= discovery.len(), "order");
            }
        }
    }
    ensure!(remaining.is_empty(), "selection");
    let (mut tests, mut elapsed, startup) = passes.swap_remove(index);
    // Keep setup and a millisecond of rounding slack per discarded example.
    // Otherwise a slow suffix becomes apparent boot time for every mutant.
    for test in tests.iter().skip(discovery.len()) {
        elapsed = elapsed
            .checked_sub(Duration::from_millis(test.duration_ms.saturating_sub(1)))
            .context("timings")?;
    }
    tests.truncate(discovery.len());
    Ok((tests, elapsed, startup))
}

pub async fn load(
    o: &Options,
    project: &Project,
    worker: &mut Worker,
    request: &Value,
    path: &Path,
) -> Result<(Vec<Test>, Duration, Startup)> {
    ensure!(
        matches!(o.runner.as_deref(), Some("rspec" | "minitest"))
            && o.plugin.is_empty()
            && o.ruby_arg.is_empty()
            && o.build_command.is_none(),
        "configuration"
    );
    ensure!(request.get("tests").is_none(), "shared-examples");
    let minitest = o.runner.as_deref() == Some("minitest");
    if minitest && request.get("locations").is_some() {
        ensure!(request["files"] == json!(project.tests), "selection");
    }
    let workers = evidence(o, path)?;
    let loaded: HashSet<_> = workers.iter().flat_map(|w| &w.files).collect();
    ensure!(loaded == project.tests.iter().collect(), "files");
    let prefix = match request.get("locations") {
        Some(locations) if minitest => {
            // Reject partial selections before starting Ruby. Discovery and
            // combine still check every ID, including tests sharing a line.
            let wanted: HashSet<String> = serde_json::from_value(locations.clone())?;
            for test in workers.iter().flat_map(|w| &w.tests) {
                let file = test["file"].as_str().context("selection")?;
                ensure!(
                    wanted.contains(&format!("{file}:{}", test["line"])),
                    "selection"
                );
            }
            None
        }
        Some(_) => Some(prefix_worker(&workers, request)?),
        None => None,
    };
    let mut discover = request.clone();
    discover["config_root"] = json!(env::current_dir()?);
    discover["dry_run"] = json!(true);
    discover["baseline_discovery"] = json!(true);
    let start = std::time::Instant::now();
    let response = worker
        .baseline("discovery (CI baseline)", "discovery", discover, None, None)
        .await;
    super::timing(o, "ci_discovery", start.elapsed())?;
    let mut response = response.context("discovery")?;
    let runtime = response.baseline_runtime.take().context("runtime")?;
    if prefix.is_some() {
        check_guard(response.selection_guard.as_deref())?;
    }
    let discovery = original(response, true).context("discovery")?;
    let sources: HashSet<_> = project
        .sites
        .iter()
        .filter(|s| s.pending())
        .map(|s| s.path.as_ref())
        .collect();
    let passes = workers.into_iter().map(|producer| {
        ensure!(producer.runtime == runtime, "runtime");
        ensure!(
            sources
                .iter()
                .all(|path| producer.startup.validate_branches(path, &producer.branches)),
            "branches"
        );
        // An excluded first example can bring its group's setup into the
        // snapshot even though the mutation selection would skip that group.
        ensure!(producer.tests[0]["status"] != "excluded", "startup");
        let tests = producer
            .tests
            .into_iter()
            .map(|value| {
                ensure!(value["duration_ms"].is_u64(), "timings");
                serde_json::from_value(value).context("outcomes")
            })
            .collect::<Result<Vec<Test>>>()?;
        Ok((
            tests,
            Duration::from_millis(producer.elapsed_ms),
            producer.startup,
        ))
    });
    if let Some(index) = prefix {
        let selected = select_prefix(
            passes.collect::<Result<Vec<_>>>()?,
            index,
            &sources,
            &discovery,
            &request["locations"],
        )?;
        return super::combine(&sources, discovery, [Ok(selected)].into_iter());
    }
    super::combine(&sources, discovery, passes)
}

#[test]
fn prefix_deadline_keeps_boot_time_without_the_slow_tail() -> Result<()> {
    let example = |line, duration_ms| Test {
        id: format!("rspec:spec/age_spec.rb[1:{line}]"),
        file: "spec/age_spec.rb".into(),
        name: format!("age {line}"),
        status: "passed".into(),
        line,
        duration_ms,
        message: None,
    };
    let tests = vec![example(1, 10), example(2, 300_000), example(3, 0)];
    let pass = (tests, Duration::from_millis(300_110), Startup::default());
    let (selected, elapsed, _) = select_prefix(
        vec![pass],
        0,
        &HashSet::new(),
        &[example(1, 0)],
        &json!(["spec/age_spec.rb:1"]),
    )?;
    assert_eq!(selected.len(), 1);
    assert_eq!(elapsed, Duration::from_millis(111));
    Ok(())
}
