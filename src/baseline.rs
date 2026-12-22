//! Share just the original pass of a trusted CI run. Each shard still
//! measures its own disabled switches and verifies the resulting test IDs.
use crate::{
    cache::update,
    options::{Level, Options},
    shard::digest,
};
use anyhow::{Context, Result, ensure};
use ruby_mutation_testing::{Test, coverage::Startup};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env, fs, io::Write, path::Path, time::Duration};

#[derive(Deserialize)]
pub struct Original {
    inputs: String,
    request: String,
    environment: String,
    pub tests: Vec<Test>,
    pub elapsed: Duration,
    pub startup: Startup,
}

// Include application variables and database templates without serializing
// their values. Different environments run the ordinary local baseline.
fn environment() -> String {
    let mut hash = Sha256::new();
    for (name, value) in env::vars_os().collect::<BTreeMap<_, _>>() {
        update(&mut hash, "key", name.as_encoded_bytes());
        update(&mut hash, "value", value.as_encoded_bytes());
    }
    format!("{:x}", hash.finalize())
}

pub fn save(
    o: &Options,
    path: &Path,
    request: &Value,
    tests: &[Test],
    elapsed: Duration,
    startup: &Startup,
) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let root = env::current_dir()?;
    if let Ok(relative) = dir.canonicalize()?.strip_prefix(&root) {
        ensure!(
            relative.starts_with("reports") || relative.starts_with("tmp"),
            "Save baseline evidence under reports/, tmp/ or outside the checkout"
        );
    }
    let original = json!({"inputs":o.baseline_key.as_ref().context("Missing baseline inputs")?,
        "request":digest(request)?, "environment":environment(), "tests":tests,
        "elapsed":elapsed, "startup":startup});
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(
        &mut file,
        &json!({"sha256":digest(&original)?, "original":original}),
    )?;
    file.flush()?;
    file.persist_noclobber(path)
        .with_context(|| format!("Cannot create new baseline {}", path.display()))?;
    Ok(())
}

pub fn load(o: &Options) -> Result<Option<Original>> {
    let Some(path) = &o.baseline_file else {
        return Ok(None);
    };
    ensure!(
        !crate::conflicts_with_output(
            o,
            &path
                .canonicalize()
                .with_context(|| path.display().to_string())?
        ),
        "--baseline-file must be distinct from report and log outputs"
    );
    let mut data: Value =
        serde_json::from_slice(&fs::read(path).with_context(|| path.display().to_string())?)
            .context("Invalid original baseline")?;
    let original = data
        .get_mut("original")
        .context("Missing original baseline")?
        .take();
    ensure!(
        original.is_object() && data["sha256"] == digest(&original)?,
        "Invalid original baseline checksum"
    );
    let original: Original = serde_json::from_value(original)?;
    ensure!(
        Some(&original.inputs) == o.baseline_key.as_ref(),
        "Stale baseline or incompatible run, settings, source, tests or coverage"
    );
    ensure!(
        original.tests.iter().any(|t| t.status == "passed")
            && original
                .tests
                .iter()
                .all(|t| matches!(t.status.as_str(), "passed" | "skipped" | "excluded")),
        "Invalid original test outcomes"
    );
    Ok(Some(original))
}

impl Original {
    pub fn for_request(self, o: &Options, request: &Value) -> Result<Option<Self>> {
        if self.request != digest(request)? || self.environment != environment() {
            o.log(
                Level::Info,
                "Baseline selection or environment changed, running original locally",
            )?;
            return Ok(None);
        }
        o.log(Level::Info, "Reusing verified original baseline")?;
        Ok(Some(self))
    }
}
