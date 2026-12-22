//! Run baseline tests in isolated Ruby processes. Each loads the same
//! files, including setup-only files, and executes a disjoint list of IDs.
use super::{
    Evidence, combine,
    instrumented::{Observation, Plan},
    log, resource_value,
};
use crate::{
    engine::{original, prepare, rspec_path},
    options::Options,
    process::{BaselineProgress, Response, Worker},
    project::Project,
    shard::assign,
    workspace::Workspace,
};
use anyhow::{Context, Result};
use ruby_mutation_testing::{Test, coverage::Startup};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::task::JoinSet;

fn split(tests: &[Test], count: u32) -> Vec<Vec<String>> {
    // Keep examples from the same rerun file together, including shared specs.
    let mut files = BTreeMap::<_, Vec<String>>::new();
    for test in tests.iter().filter(|t| t.status != "excluded") {
        let file = rspec_path(&test.id).unwrap_or(&test.file);
        files.entry(file).or_default().push(test.id.clone());
    }
    let costs = files
        .iter()
        .map(|(file, ids)| (file.to_string(), ids.len() as u128))
        .collect();
    let owners = assign(costs, count);
    let mut batches = vec![Vec::new(); files.len().min(count as usize)];
    for (file, ids) in files {
        batches[owners[file] as usize - 1].extend(ids);
    }
    batches
}

fn resources(o: &Options, slot: u32, count: Option<usize>) -> Result<Vec<(String, String)>> {
    let mut values = Vec::new();
    let mut redis = Vec::new();
    for entry in &o.baseline_resource {
        let (name, template) = entry.split_once('=').context("Missing resource template")?;
        // Worker::command already isolates all RMT connections by worker.
        // Keep the preparation shard's validated database names and guards.
        if name.starts_with("RMT_") && name.ends_with("_DATABASE_URL") {
            continue;
        }
        let value = resource_value(name, template, slot, o.baseline_shards, &mut redis)?;
        if name == "TEST_ENV_NUMBER"
            && let Some(count) = count
        {
            values.push(("PARALLEL_TEST_GROUPS".into(), count.to_string()));
        }
        if name == "DATABASE_URL" {
            crate::options::validate_database(&value, false)?;
        }
        values.push((name.to_owned(), value));
    }
    Ok(values)
}

// Preparation workers and mutation consumers need not have the same
// topology. Validate all consumer slots with the actual consumer environment.
pub async fn consumer_slots(o: &Options, worker: &mut Worker) -> Result<Option<Value>> {
    let count = o.baseline_shards.context("Missing numbered shards")? as usize;
    // A {worker} suffix alone repeats on every shard. Named writable
    // connections also need a validated shard-specific database.
    for name in o
        .database_urls
        .keys()
        .filter(|name| !o.shared_read_only.contains(name))
    {
        let key = if name == "primary" {
            "RMT_DATABASE_URL=".to_owned()
        } else {
            format!("RMT_{}_DATABASE_URL=", name.to_ascii_uppercase())
        };
        if !o.baseline_resource.iter().any(|r| r.starts_with(&key)) {
            log(o, "instrumentation=local reason=unverified-database-slot")?;
            return Ok(None);
        }
    }
    if !o.rails_slots() {
        return Ok(Some(Value::Null));
    }
    if count > 1024 {
        log(o, "instrumentation=local reason=database-slot-count")?;
        return Ok(None);
    }
    let bindings = (1..=count)
        .map(|id| resources(o, id as u32, None))
        .collect::<Result<Vec<_>>>()?;
    database_slots(o, worker, &bindings, true).await
}

async fn database_slots(
    o: &Options,
    worker: &mut Worker,
    bindings: &[Vec<(String, String)>],
    consumers: bool,
) -> Result<Option<Value>> {
    let count = bindings.len();
    let result = worker
        .run(
            json!({"verify_database_slots": bindings, "consumer_slots": consumers}),
            None,
            o.baseline_timeout.saturating_mul(1000),
        )
        .await?;
    let databases = result.database_slots;
    if databases
        .as_array()
        .is_some_and(|slots| slots.len() == count && slots.iter().all(Value::is_object))
    {
        return Ok(Some(databases));
    }
    let reason = if databases == "database-overlap" {
        "database-overlap (isolate every writable database, including hidden connections)"
            .to_owned()
    } else if let Some(name) = databases["invalid_connection"].as_str()
        && regex::Regex::new(r"^[a-z][a-z0-9_]{0,62}$")?.is_match(name)
    {
        format!("database-configuration ({name} expected a test database on a supported adapter)")
    } else {
        "database-configuration (check test names, URL overrides and shared readers in database.yml)".to_owned()
    };
    let status = if consumers {
        "instrumentation=local"
    } else {
        "workers=1"
    };
    log(o, &format!("{status} reason={reason}"))?;
    Ok(None)
}

pub async fn run(
    o: &Options,
    project: &Project,
    worker: &mut Worker,
    request: &Value,
) -> Result<Option<Evidence>> {
    let measure = |id, result, dir: &std::path::Path, elapsed| {
        let tests = original(result, true)
            .with_context(|| format!("Original baseline worker {id} failed"))?;
        Ok((tests, elapsed, Startup::load(dir)?))
    };
    let Some((tests, mut passes)) = collect(o, project, worker, request, None, measure).await?
    else {
        return Ok(None);
    };
    // Discovery already recorded the excluded identities without executing them.
    passes
        .first_entry()
        .unwrap()
        .get_mut()
        .0
        .extend(tests.iter().filter(|t| t.status == "excluded").cloned());
    let sources = project
        .sites
        .iter()
        .filter(|s| s.pending())
        .map(|s| s.path.as_ref())
        .collect();
    match combine(&sources, tests, passes.into_values().map(Ok)) {
        Ok(merged) => Ok(Some(merged)),
        Err(reason) => {
            log(o, &format!("workers=1 reason={reason}"))?;
            Ok(None)
        }
    }
}

pub async fn instrumented(
    o: &Options,
    project: &Project,
    worker: &mut Worker,
    request: &Value,
    plan: Arc<Plan>,
    dir: &std::path::Path,
) -> Result<Option<Observation>> {
    let probe = plan.clone();
    let Some((tests, workers)) = collect(
        o,
        project,
        worker,
        request,
        Some((plan.clone(), dir)),
        move |_, result, dir, elapsed| probe.measure(result, dir, elapsed, true),
    )
    .await?
    else {
        return Ok(None);
    };
    let passes = workers.into_values().collect();
    match super::instrumented::combine(&plan, project, tests, passes) {
        Ok(merged) => Ok(Some(merged)),
        Err(reason) => {
            log(
                o,
                &format!("instrumented workers=1 pass=2/2 reason={reason}"),
            )?;
            Ok(None)
        }
    }
}

async fn collect<T: Send + 'static>(
    o: &Options,
    project: &Project,
    worker: &mut Worker,
    request: &Value,
    plan: Option<(Arc<Plan>, &std::path::Path)>,
    measure: impl Fn(usize, Response, &std::path::Path, Duration) -> Result<T> + Clone + Send + 'static,
) -> Result<Option<(Vec<Test>, BTreeMap<usize, T>)>> {
    let mut count = o.baseline_workers.unwrap_or(1);
    if !o.baseline_resource.is_empty() {
        count = count.min(o.baseline_shards.unwrap_or(count));
    }
    if o.fixed_database()
        && !o.rails_slots()
        && !o
            .baseline_resource
            .iter()
            .any(|v| v.starts_with("DATABASE_URL="))
    {
        log(o, "workers=1 reason=fixed-database")?;
        return Ok(None);
    }
    if count < 2
        || !o.plugin.is_empty()
        || request["files"]
            .as_array()
            .is_none_or(|files| files.len() < 2)
    {
        log(o, "workers=1 reason=selection-or-plugins")?;
        return Ok(None);
    }
    let mut discovery = request.clone();
    discovery["dry_run"] = json!(true);
    discovery["baseline_discovery"] = json!(true);
    let tests = original(
        worker
            .baseline(
                "discovery (parallel baseline)",
                "discovery",
                discovery,
                None,
                None,
            )
            .await?,
        true,
    )?;
    let plan = if let Some((plan, dir)) = plan {
        super::instrumented::take_outside(dir)?;
        Some(plan)
    } else {
        None
    };
    let batches = split(&tests, count);
    if batches.len() < 2 {
        log(o, "workers=1 reason=selection")?;
        return Ok(None);
    }
    let count = batches.len();
    let bindings = (1..=count)
        .map(|id| resources(o, id as u32, Some(count)))
        .collect::<Result<Vec<_>>>()?;
    let mut databases = if o.rails_slots() {
        let Some(slots) = database_slots(o, worker, &bindings, false).await? else {
            return Ok(None);
        };
        slots
    } else {
        Value::Null
    };
    let (phase, pass) = if plan.is_some() {
        log(o, &format!("instrumented workers={count} pass=2/2"))?;
        ("instrumented", "2/2")
    } else {
        log(o, &format!("reuse=local workers={count}"))?;
        ("original", "1/1")
    };
    let progress = tempfile::tempdir()?;
    if let Some(state) = &o.compact {
        let mut status = BaselineProgress::parallel(
            progress.path(),
            batches.len(),
            BaselineProgress::selected(&tests),
        );
        status.label = format!("{phase} workers={count} pass={pass}");
        state.lock().unwrap().baseline = Some(status);
    }
    let mut tasks = JoinSet::new();
    let files = Arc::new(project.files.clone());
    for (index, (ids, resources)) in batches.into_iter().zip(bindings).enumerate() {
        let id = index + 1;
        let mut batch = json!({"files":request["files"], "tests":ids, "full_suite":true,
            "bail":false,"track_tests":false,"exclude_test":o.exclude_test,"exclude_tag":o.exclude_tag});
        let plan = plan.clone();
        if plan.is_some() {
            batch["track_probes"] = request["track_probes"].clone();
            batch["track_tests"] = request["track_tests"].clone();
        }
        if !databases.is_null() {
            batch["slot_databases"] = databases[index].take();
        }
        if o.compact.is_some() {
            batch["progress"] = json!(progress.path().join(id.to_string()));
        }
        let files = files.clone();
        let options = o.clone();
        let measure = measure.clone();
        tasks.spawn(async move {
            let (ws, mut child, options) = tokio::task::spawn_blocking(move || {
                let ws = Workspace::new(&options, &files)?;
                let child = Worker::new(&options, &ws.root, id)?;
                Ok::<_, anyhow::Error>((ws, child, options))
            })
            .await??;
            child.baseline_resources = resources;
            prepare(&options, &mut child).await?;
            if let Some(plan) = plan {
                plan.install(&ws)?;
            }
            let dir = tempfile::tempdir()?;
            let start = Instant::now();
            let result = if options.compact.is_some() {
                child
                    .run(
                        batch,
                        Some(dir.path()),
                        options.baseline_timeout.saturating_mul(1000),
                    )
                    .await?
            } else {
                child
                    .baseline(
                        &format!("{phase} worker={id}"),
                        pass,
                        batch,
                        Some(dir.path()),
                        None,
                    )
                    .await?
            };
            Ok::<_, anyhow::Error>((id, measure(id, result, dir.path(), start.elapsed())?))
        });
    }
    let mut passes = BTreeMap::new();
    while let Some(result) = tasks.join_next().await {
        let (id, pass) = result??;
        passes.insert(id, pass);
    }
    if let Some(state) = &o.compact {
        state.lock().unwrap().baseline = None;
    }
    Ok(Some((tests, passes)))
}
