//! A shard carries commitments to the complete selection and the run inputs.
//! Merge validates those commitments without loading the application again.
use crate::{cache::update, options::Options, project::Project, report};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    process::Command,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Partition {
    // None denotes arbitrary ID lists. Numbered shards must all be present,
    // even those to which no ID hashes.
    number: Option<u32>,
    total: Option<u32>,
    inputs: String,
    selection: String,
}

fn owner(id: &str, total: u32) -> Result<u32> {
    ensure!(
        id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid mutation ID"
    );
    Ok((u128::from_str_radix(id, 16)? % u128::from(total)) as u32 + 1)
}

fn digest(value: impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?)))
}

fn inputs(o: &Options, p: &Project) -> Result<String> {
    let mut h = Sha256::new();
    let settings = json!([
        p.runtime,
        p.tests,
        o.runner,
        o.rails,
        o.shared_read_only,
        o.exclude_test,
        o.exclude_tag,
        o.coverage,
        o.ignored_coverage,
        o.static_policy,
        o.pr,
        o.diff_scope,
        o.mutate,
        o.tests,
        o.exclude,
        o.ignore,
        o.no_bail,
        o.preload,
        o.timeout_ms,
        o.selected_timeout_floor_ms,
        o.example_timeout_ms,
        o.timeout_factor,
        o.baseline_timeout,
        o.retries,
        o.ruby_arg,
        o.build_command,
        o.checker,
        o.plugin,
        o.in_place,
        o.max_worker_reuse
    ]);
    update(&mut h, "settings", &serde_json::to_vec(&settings)?);
    if env::current_dir()?
        .ancestors()
        .any(|dir| dir.join(".git").exists())
    {
        let head = Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .output()?;
        ensure!(
            head.status.success(),
            "Cannot identify the commit for sharding"
        );
        update(&mut h, "HEAD", &head.stdout);
    }
    for name in ["GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT", "RMT_RUN_ID"] {
        if let Ok(id) = env::var(name) {
            update(&mut h, name, id.as_bytes());
        }
    }
    for (name, path) in [
        (
            "coverage",
            o.coverage_file
                .as_deref()
                .map(ruby_mutation_testing::coverage::Coverage::report_path),
        ),
        ("manifest", o.coverage_manifest.clone()),
    ] {
        if let Some(path) = path {
            update(
                &mut h,
                name,
                &fs::read(&path).with_context(|| path.display().to_string())?,
            );
        }
    }
    Ok(crate::cache::project_inputs(h, o, p, None)?.0)
}

fn identity(path: &str, source: &str, m: &Value) -> Result<String> {
    digest((
        path,
        source,
        &m["mutatorName"],
        &m["replacement"],
        &m["location"],
    ))
}

pub fn select(o: &mut Options, p: &mut Project) -> Result<()> {
    ensure!(
        env::var_os("RMT_EDITOR_IDS").is_none(),
        "Editor selections cannot be sharded"
    );
    let mut requested = HashSet::new();
    let (number, total) = if let Some(spec) = &o.shard {
        let (i, n) = spec.split_once('/').context("Expected --shard I/N")?;
        let (i, n) = (i.parse::<u32>()?, n.parse::<u32>()?);
        ensure!(i > 0 && i <= n, "Expected 1 <= shard number <= total");
        (Some(i), Some(n))
    } else {
        let path = o.ids_file.as_ref().context("Missing ID list")?;
        for line in fs::read_to_string(path)
            .with_context(|| path.display().to_string())?
            .lines()
        {
            let id = line.trim();
            ensure!(
                !id.is_empty() && requested.insert(id.to_owned()),
                "Empty or duplicate mutation ID in {}",
                path.display()
            );
        }
        (None, None)
    };
    let mut selection = BTreeMap::new();
    let mut sources = BTreeMap::new();
    let mut selected = vec![];
    for mut site in p.sites.drain(..) {
        let id = site.record["id"].as_str().context("Missing mutation ID")?;
        let source = sources
            .entry(site.path.clone())
            .or_insert_with(|| format!("{:x}", Sha256::digest(site.source.as_bytes())));
        selection.insert(id.to_owned(), identity(&site.path, source, &site.record)?);
        let keep = if let Some(n) = total {
            Some(owner(id, n)?) == number
        } else {
            requested.remove(id)
        };
        if keep {
            site.index = selected.len();
            selected.push(site);
        }
    }
    ensure!(
        requested.is_empty(),
        "ID file contains mutations outside the selection"
    );
    p.sites = selected;
    o.partition = Some(Partition {
        number,
        total,
        inputs: inputs(o, p)?,
        selection: digest(selection)?,
    });
    o.threshold = None;
    o.reporters.retain(|r| r != "dashboard");
    if !o.reporter("json") {
        o.reporters.push("json".into());
    }
    Ok(())
}

pub fn merge(o: &Options) -> Result<bool> {
    ensure!(!o.inputs.is_empty(), "merge needs JSON shard reports");
    let mut expected = None;
    let mut numbers = HashSet::new();
    let mut selection = BTreeMap::new();
    let mut tests = BTreeMap::new();
    let mut merged = crate::document(o, &[], &[]);
    for path in &o.inputs {
        let mut part: Value = serde_json::from_reader(
            fs::File::open(path).with_context(|| path.display().to_string())?,
        )
        .with_context(|| format!("Invalid report {}", path.display()))?;
        ensure!(
            part["schemaVersion"] == merged["schemaVersion"]
                && part["framework"] == merged["framework"],
            "Incompatible report version"
        );
        ensure!(
            part.get("partial").is_none() && part.get("testPaths").is_none(),
            "Expected completed shard results, not a partial or discovery report"
        );
        let mut config = part["config"].take();
        let mut meta: Partition = serde_json::from_value(
            config
                .as_object_mut()
                .and_then(|v| v.remove("shard"))
                .context("Expected a shard report")?,
        )?;
        let index = meta.number.take();
        if let Some(total) = meta.total {
            let i = index.context("Missing shard number")?;
            ensure!(
                i > 0 && i <= total && numbers.insert(i),
                "Duplicate or invalid shard {i}/{total}"
            );
        } else {
            ensure!(index.is_none(), "Missing shard count");
        }
        if expected.is_none() {
            merged["config"] = config.clone();
            expected = Some(meta.clone());
        }
        ensure!(
            expected.as_ref() == Some(&meta) && config == merged["config"],
            "Mixed shard inputs"
        );
        for (path, file) in part["files"].as_object().context("Missing files")? {
            let source = format!(
                "{:x}",
                Sha256::digest(
                    file["source"]
                        .as_str()
                        .context("Missing source")?
                        .as_bytes()
                )
            );
            let items = file["mutants"].as_array().context("Missing mutants")?;
            ensure!(!items.is_empty(), "Empty file in shard report");
            for m in items {
                let id = m["id"].as_str().context("Missing mutation ID")?;
                if let Some(n) = meta.total {
                    ensure!(
                        Some(owner(id, n)?) == index,
                        "Mutation {id} assigned to the wrong shard"
                    );
                }
                ensure!(
                    matches!(
                        m["status"].as_str(),
                        Some(
                            "Killed"
                                | "Survived"
                                | "NoCoverage"
                                | "Timeout"
                                | "CompileError"
                                | "Ignored"
                        )
                    ),
                    "Failed, pending or invalid mutation {id}"
                );
                ensure!(
                    selection
                        .insert(id.to_owned(), identity(path, &source, m)?)
                        .is_none(),
                    "Overlapping mutation {id}"
                );
            }
            let target = &mut merged["files"][path];
            if target.is_null() {
                *target = file.clone();
            } else {
                ensure!(
                    target["source"] == file["source"] && target["language"] == file["language"],
                    "Conflicting source for {path}"
                );
                target["mutants"]
                    .as_array_mut()
                    .context("Missing mutants")?
                    .extend_from_slice(items);
            }
        }
        for (path, file) in part["testFiles"].as_object().context("Missing testFiles")? {
            for test in file["tests"].as_array().context("Missing tests")? {
                let id = test["id"].as_str().context("Missing test ID")?;
                let entry = (path.clone(), test.clone());
                if let Some(old) = tests.insert(id.to_owned(), entry.clone()) {
                    ensure!(old == entry, "Conflicting test {id}");
                }
            }
        }
    }
    let meta = expected.context("Missing shard metadata")?;
    ensure!(
        meta.total.is_none_or(|n| numbers.len() == n as usize),
        "Incomplete shard set"
    );
    ensure!(
        digest(selection)? == meta.selection,
        "Incomplete or inconsistent mutation selection"
    );
    for file in merged["files"]
        .as_object_mut()
        .context("Missing files")?
        .values_mut()
    {
        let mutants = file["mutants"].as_array_mut().context("Missing mutants")?;
        for mutant in mutants.iter() {
            for key in ["coveredBy", "killedBy"] {
                if let Some(ids) = mutant.get(key) {
                    for id in ids.as_array().context("Invalid test references")? {
                        let id = id.as_str().context("Invalid test ID")?;
                        ensure!(tests.contains_key(id), "Unknown test {id} in {key}");
                    }
                }
            }
        }
        mutants.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    }
    for (path, test) in tests.into_values() {
        let file = &mut merged["testFiles"][path];
        if file.is_null() {
            *file = json!({"tests":[]});
        }
        file["tests"]
            .as_array_mut()
            .context("Missing tests")?
            .push(test);
    }
    report::finish(o, &merged)
}
