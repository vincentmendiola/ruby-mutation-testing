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

fn resource(name: &str, template: &str) -> bool {
    if template.matches("{shard}").count() != 1
        || !name
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c == b'_' || c.is_ascii_digit())
    {
        return false;
    }
    match name {
        "TEST_ENV_NUMBER" | "REDIS_DB" | "VALKEY_DB" => template == "{shard}",
        "REDIS_URL" | "VALKEY_URL" => redis_slot(template),
        _ if name.ends_with("_REDIS_URL") || name.ends_with("_VALKEY_URL") => redis_slot(template),
        _ if name == "DATABASE_URL"
            || name.starts_with("RMT_") && name.ends_with("_DATABASE_URL") =>
        {
            // A common final slot across all database names prevents both
            // ambiguous digits and swapping shard/worker across connections.
            let path = template.split(['?', '#']).next().unwrap();
            let Some((_, db)) = path.rsplit_once('/') else {
                return false;
            };
            let db = db.strip_suffix(".sqlite3").unwrap_or(db);
            db.strip_suffix("{shard}")
                .is_some_and(|prefix| prefix.ends_with(['_', '-', '.']))
        }
        _ => {
            name == "TMPDIR"
                || [
                    "_NAMESPACE",
                    "_TMPDIR",
                    "_TMP_DIR",
                    "_CACHE_DIR",
                    "_STORAGE_ROOT",
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix))
        }
    }
}

fn redis_slot(template: &str) -> bool {
    matches!(template.split_once("://"),
        Some(("redis" | "rediss" | "valkey" | "valkeys", address))
        if address.split_once('/').is_some_and(|(endpoint, db)|
            !endpoint.is_empty() && !endpoint.contains(['?', '#']) && db == "{shard}"))
}

pub fn environment(resources: &[String], slot: u32) -> Result<String> {
    let mut variables = env::vars_os().collect::<BTreeMap<_, _>>();
    for entry in resources {
        let (name, template) = entry
            .split_once('=')
            .context("Expected --baseline-resource NAME=TEMPLATE")?;
        ensure!(
            resource(name, template),
            "Expected a supported test resource with one {{shard}} slot"
        );
        let expected = template.replace("{shard}", &slot.to_string());
        ensure!(
            variables.remove(std::ffi::OsStr::new(name)).as_deref()
                == Some(std::ffi::OsStr::new(&expected)),
            "Missing, duplicate or incorrect {name} for baseline slot {slot}"
        );
    }
    // The verified templates are part of the hard input fingerprint. Every
    // other environment difference requires an independent original run.
    let mut hash = Sha256::new();
    for (name, value) in variables {
        update(&mut hash, "key", name.as_encoded_bytes());
        update(&mut hash, "value", value.as_encoded_bytes());
    }
    Ok(format!("{:x}", hash.finalize()))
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
        "request":digest(request)?, "environment":o.baseline_environment, "tests":tests,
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
        let (reuse, status) = if self.request != digest(request)? {
            (false, "reuse=local reason=selection")
        } else if Some(&self.environment) != o.baseline_environment.as_ref() {
            (false, "reuse=local reason=environment")
        } else {
            (true, "reuse=shared")
        };
        if o.compact.is_some() {
            crate::stderr_line(format!(
                "shard {} phase=baseline {status}",
                o.shard.as_deref().unwrap_or("1/1")
            ))?;
        } else {
            o.log(Level::Info, &format!("Original baseline {status}"))?;
        }
        Ok(reuse.then_some(self))
    }
}

#[test]
fn only_resource_slots_can_vary() {
    assert!(resource(
        "RMT_DATABASE_URL",
        "postgresql://localhost/test_{worker}_{shard}"
    ));
    assert!(resource("TMPDIR", "/tmp/test-{shard}"));
    for (name, template) in [
        ("RUBYOPT", "-r{shard}"),
        ("CACHE_NAMESPACE", "fixed"),
        ("TEST_ENV_NUMBER", "{shard}{shard}"),
        ("RMT_DATABASE_URL", "postgresql://host{shard}/test_{worker}"),
        ("RMT_DATABASE_URL", "postgresql://host/test_{worker}{shard}"),
        (
            "RMT_DATABASE_URL",
            "postgresql://host/test_{shard}1{worker}",
        ),
        (
            "RMT_DATABASE_URL",
            "postgresql://host/test_{worker}1{shard}",
        ),
        (
            "RMT_DATABASE_URL",
            "postgresql://host/test_{shard}_{worker}",
        ),
        ("REDIS_URL", "redis://host:{shard}/1"),
        ("REDIS_URL", "redis://host/1?slot={shard}"),
        ("REDIS_URL", "redis://host/{shard}?db=0"),
    ] {
        assert!(!resource(name, template), "{name}");
    }
}
