//! Run the original tests in isolated Ruby processes. Each loads the same
//! files, including setup-only files, and executes a disjoint list of IDs.
use super::{Evidence, combine, log, resource_value};
use crate::{
    engine::{original, prepare, rspec_path},
    options::Options,
    process::{BaselineProgress, Worker},
    project::Project,
    shard::assign,
    workspace::Workspace,
};
use anyhow::{Context, Result};
use ruby_mutation_testing::{Test, coverage::Startup};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Instant};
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

fn resources(o: &Options, slot: u32, count: usize) -> Result<Vec<(String, String)>> {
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
        if name == "TEST_ENV_NUMBER" {
            values.push(("PARALLEL_TEST_GROUPS".into(), count.to_string()));
        }
        if name == "DATABASE_URL" {
            crate::options::validate_database(&value, false)?;
        }
        values.push((name.to_owned(), value));
    }
    Ok(values)
}

pub async fn run(
    o: &Options,
    project: &Project,
    worker: &mut Worker,
    request: &Value,
) -> Result<Option<Evidence>> {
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
    let batches = split(&tests, count);
    if batches.len() < 2 {
        log(o, "workers=1 reason=selection")?;
        return Ok(None);
    }
    let count = batches.len();
    let bindings = (1..=count)
        .map(|id| resources(o, id as u32, count))
        .collect::<Result<Vec<_>>>()?;
    let mut databases = Value::Null;
    if o.rails_slots() {
        let result = worker
            .run(
                json!({"verify_database_slots": bindings}),
                None,
                o.baseline_timeout.saturating_mul(1000),
            )
            .await?;
        databases = result.database_slots;
        if !databases
            .as_array()
            .is_some_and(|slots| slots.len() == count && slots.iter().all(Value::is_object))
        {
            let reason = if databases == "database-overlap" {
                "database-overlap (isolate every writable database, including hidden connections)"
            } else {
                "database-configuration (check test names, URL overrides and shared readers in database.yml)"
            };
            log(o, &format!("workers=1 reason={reason}"))?;
            return Ok(None);
        }
    }
    log(o, &format!("reuse=local workers={count}"))?;
    let progress = tempfile::tempdir()?;
    if let Some(state) = &o.compact {
        state.lock().unwrap().baseline = Some(BaselineProgress::parallel(
            progress.path(),
            batches.len(),
            BaselineProgress::selected(&tests),
        ));
    }
    let mut tasks = JoinSet::new();
    let files = Arc::new(project.files.clone());
    for (index, (ids, resources)) in batches.into_iter().zip(bindings).enumerate() {
        let id = index + 1;
        let mut batch = json!({"files":request["files"], "tests":ids, "full_suite":true,
            "bail":false,"track_tests":false,"exclude_test":o.exclude_test,"exclude_tag":o.exclude_tag});
        if !databases.is_null() {
            batch["slot_databases"] = databases[index].take();
        }
        if o.compact.is_some() {
            batch["progress"] = json!(progress.path().join(id.to_string()));
        }
        let files = files.clone();
        let options = o.clone();
        tasks.spawn(async move {
            let (_ws, mut child, options) = tokio::task::spawn_blocking(move || {
                let ws = Workspace::new(&options, &files)?;
                let child = Worker::new(&options, &ws.root, id)?;
                Ok::<_, anyhow::Error>((ws, child, options))
            })
            .await??;
            child.baseline_resources = resources;
            prepare(&options, &mut child).await?;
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
                        &format!("original worker={id}"),
                        "1/1",
                        batch,
                        Some(dir.path()),
                        None,
                    )
                    .await?
            };
            let elapsed = start.elapsed();
            let tests = original(result, true)
                .with_context(|| format!("Original baseline worker {id} failed"))?;
            Ok::<_, anyhow::Error>((id, (tests, elapsed, Startup::load(dir.path())?)))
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
