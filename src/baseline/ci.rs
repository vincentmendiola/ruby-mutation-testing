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
    files: Vec<String>,
    commit: String,
    run_id: String,
    attempt: String,
    runtime: String,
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
        manifest["runner"] == "rspec" && manifest["run_id"] == format!("{run}-{attempt}"),
        "run"
    );
    let mut expected: HashSet<String> = serde_json::from_value(manifest["expected"].clone())?;
    let mut tags = o.exclude_tag.clone();
    let mut ids = o.exclude_test.clone();
    tags.sort();
    ids.sort();
    for producer in &export.workers {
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

// Use the current runner's filtered identities and order. SimpleCov locations
// alone cannot distinguish multiple consumers of a shared definition.
pub fn selected(discovery: Vec<Test>, mut recorded: HashMap<String, Test>) -> Result<Vec<Test>> {
    ensure!(discovery.len() == recorded.len(), "selection");
    let mut tests = Vec::with_capacity(discovery.len());
    for test in discovery {
        let saved = recorded.remove(&test.id).context("selection")?;
        ensure!(
            saved.file == test.file
                && saved.line == test.line
                && saved.name == test.name
                && (test.status == "excluded") == (saved.status == "excluded"),
            "selection"
        );
        tests.push(saved);
    }
    ensure!(tests.iter().any(|t| t.status == "passed"), "outcomes");
    Ok(tests)
}

pub async fn load(
    o: &Options,
    project: &Project,
    worker: &mut Worker,
    request: &Value,
    path: &Path,
) -> Result<(Vec<Test>, Duration, Startup)> {
    ensure!(
        o.runner.as_deref() == Some("rspec")
            && o.plugin.is_empty()
            && o.ruby_arg.is_empty()
            && o.build_command.is_none(),
        "configuration"
    );
    ensure!(
        request.get("locations").is_none() && request.get("tests").is_none(),
        "selection"
    );
    let workers = evidence(o, path)?;
    let loaded: HashSet<_> = workers.iter().flat_map(|w| &w.files).collect();
    ensure!(loaded == project.tests.iter().collect(), "files");
    let mut discover = request.clone();
    discover["config_root"] = json!(env::current_dir()?);
    discover["dry_run"] = json!(true);
    discover["baseline_discovery"] = json!(true);
    let mut response = worker
        .baseline("discovery (CI baseline)", "discovery", discover, None, None)
        .await
        .context("discovery")?;
    let runtime = response.baseline_runtime.take().context("runtime")?;
    let discovery = original(response, true).context("discovery")?;
    let sources: HashSet<_> = project
        .sites
        .iter()
        .filter(|s| s.pending())
        .map(|s| s.path.as_ref())
        .collect();
    let mut startup: Option<Startup> = None;
    let mut recorded = HashMap::new();
    let mut duration = 0u64;
    let mut overhead = 0;
    for producer in workers {
        ensure!(producer.runtime == runtime, "runtime");
        ensure!(
            sources
                .iter()
                .all(|path| producer.startup.validate_branches(path, &producer.branches)),
            "branches"
        );
        if let Some(first) = &startup {
            ensure!(
                sources
                    .iter()
                    .all(|path| first.agrees(&producer.startup, path)),
                "startup"
            );
        } else {
            startup = Some(producer.startup);
        }
        // An excluded first example can bring its group's setup into the
        // snapshot even though the mutation selection would skip that group.
        ensure!(producer.tests[0]["status"] != "excluded", "startup");
        let mut examples = 0u64;
        for value in producer.tests {
            ensure!(value["duration_ms"].is_u64(), "timings");
            let test: Test = serde_json::from_value(value).context("outcomes")?;
            ensure!(
                matches!(test.status.as_str(), "passed" | "skipped" | "excluded"),
                "outcomes"
            );
            examples = examples.checked_add(test.duration_ms).context("timings")?;
            ensure!(
                recorded.insert(test.id.clone(), test).is_none(),
                "duplicate"
            );
        }
        // Estimate a serial suite with one boot, not the sum of N worker boots.
        overhead = overhead.max(producer.elapsed_ms.saturating_sub(examples));
        duration = duration.checked_add(examples).context("timings")?;
    }
    let elapsed = Duration::from_millis(duration.checked_add(overhead).context("timings")?);
    Ok((
        selected(discovery, recorded)?,
        elapsed,
        startup.context("startup")?,
    ))
}
