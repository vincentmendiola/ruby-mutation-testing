//! Evidence for a single, byte-identical disabled switch plan. Consumers
//! regenerate the code locally. The artifact never supplies executable code.
use crate::{
    engine::original, process::Response, project::Project, shard::digest, workspace::Workspace,
};
use anyhow::{Context, Result, ensure};
use ruby_mutation_testing::{
    Test,
    coverage::{Coverage, Startup},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Default)]
pub struct Plan {
    pub sources: BTreeMap<String, (Arc<str>, String)>,
    pub locations: Vec<(Arc<str>, usize, usize)>,
    pub startup_sites: Vec<usize>,
    pub track_tests: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Verified {
    pub fingerprint: String,
    // Only used to reconstruct the exact literal embedded during preparation.
    // No consumer opens this path or runs the reconstructed disabled code.
    pub probe_dir: PathBuf,
    pub observation: Observation,
    pub outside: BTreeSet<usize>,
}

#[derive(Serialize, Deserialize)]
pub struct Observation {
    pub tests: Vec<Test>,
    pub elapsed: Duration,
    pub startup: Startup,
    pub hits: Vec<Option<u64>>,
    pub probes: HashMap<usize, BTreeMap<String, u64>>,
    pub context_groups: HashMap<String, String>,
}

impl Plan {
    pub fn install(&self, ws: &Workspace) -> Result<()> {
        for (path, (original, disabled)) in &self.sources {
            ws.edit(path, original, disabled)?;
        }
        Ok(())
    }

    pub fn fingerprint(
        &self,
        project: &Project,
        request: &Value,
        markers: &[(usize, usize, usize)],
        groups: &HashMap<usize, Vec<usize>>,
        switched: &HashMap<String, String>,
        ids: &HashSet<usize>,
    ) -> Result<String> {
        let mut files = BTreeMap::new();
        for (path, (_, disabled)) in &self.sources {
            files.insert(path, digest((disabled, switched.get(path)))?);
        }
        let mut runner = BTreeMap::new();
        for entry in fs::read_dir(crate::process::lib_dir())? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "rb") {
                runner.insert(
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Non-UTF8 runner file"))?,
                    format!("{:x}", Sha256::digest(fs::read(path)?)),
                );
            }
        }
        let order: Vec<_> = project
            .sites
            .iter()
            .map(|s| (&s.record["id"], s.index))
            .collect();
        digest((
            files,
            runner,
            order,
            &self.startup_sites,
            request,
            markers,
            groups.iter().collect::<BTreeMap<_, _>>(),
            ids.iter().collect::<BTreeSet<_>>(),
        ))
    }

    pub fn measure(
        &self,
        mut response: Response,
        dir: &Path,
        elapsed: Duration,
        allow_skips: bool,
    ) -> Result<Observation> {
        ensure!(
            response.timeout.is_none(),
            "Instrumented baseline timed out"
        );
        let probes = std::mem::take(&mut response.probes);
        let context_groups = std::mem::take(&mut response.context_groups);
        let tests = original(response, allow_skips)
            .context("Disabled mutation switches changed behavior")?;
        let branches = Coverage::load(dir, self.track_tests, false, None)?;
        let startup = Startup::load(dir)?;
        let hits = self
            .locations
            .iter()
            .map(|(path, line, col)| branches.branch_hits(path, *line, *col))
            .collect();
        Ok(Observation {
            tests,
            elapsed,
            startup,
            hits,
            probes,
            context_groups,
        })
    }
}

// A fork or exec can report a hit even during discovery or a discarded
// parallel pass. Drain only its markers at each measurement boundary.
pub fn take_outside(dir: &Path) -> Result<BTreeSet<usize>> {
    let mut outside = BTreeSet::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_prefix("outside-"))
            .and_then(|s| s.parse::<usize>().ok())
        {
            outside.insert(id);
            fs::remove_file(entry.path())?;
        }
    }
    Ok(outside)
}

// Combine disjoint example batches only when the startup snapshot agrees.
// Boot counters occur once in the serial suite, not once per worker.
pub fn combine(
    plan: &Plan,
    project: &Project,
    discovery: Vec<Test>,
    mut passes: Vec<Observation>,
) -> Result<Observation> {
    let sources = plan
        .startup_sites
        .iter()
        .map(|&i| project.sites[i].path.as_ref())
        .collect();
    let mut hits = Vec::new();
    let mut probes = HashMap::<_, BTreeMap<_, _>>::new();
    let mut context_groups = HashMap::new();
    for (index, pass) in passes.iter_mut().enumerate() {
        let owned: HashSet<_> = pass.tests.iter().map(|t| &t.id).collect();
        for (id, counts) in std::mem::take(&mut pass.probes) {
            for (test, count) in counts {
                ensure!(
                    owned.contains(&test)
                        && probes.entry(id).or_default().insert(test, count).is_none(),
                    "probe ownership"
                );
            }
        }
        for (test, group) in std::mem::take(&mut pass.context_groups) {
            ensure!(
                owned.contains(&test) && context_groups.insert(test, group).is_none(),
                "context ownership"
            );
        }
        ensure!(pass.hits.len() == plan.locations.len(), "marker count");
        if index == 0 {
            hits = std::mem::take(&mut pass.hits);
            continue;
        }
        for ((total, count), (path, line, col)) in
            hits.iter_mut().zip(&pass.hits).zip(&plan.locations)
        {
            match (total, count) {
                (Some(total), Some(count)) => {
                    let boot = pass.startup.branch_hits(path, *line, *col);
                    *total = total
                        .checked_add(count.checked_sub(boot).context("startup counter")?)
                        .context("branch counter overflow")?;
                }
                (None, None) => {}
                _ => anyhow::bail!("branch visibility"),
            }
        }
    }
    passes
        .first_mut()
        .context("empty instrumented pass")?
        .tests
        .extend(discovery.iter().filter(|t| t.status == "excluded").cloned());
    let (tests, elapsed, startup) = super::combine(
        &sources,
        discovery,
        passes
            .into_iter()
            .map(|p| Ok((p.tests, p.elapsed, p.startup))),
    )?;
    Ok(Observation {
        tests,
        elapsed,
        startup,
        hits,
        probes,
        context_groups,
    })
}
