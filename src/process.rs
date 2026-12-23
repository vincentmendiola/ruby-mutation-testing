use crate::options::{Level, Options};
use anyhow::{Context, Result, bail, ensure};
use ruby_mutation_testing::Test;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::AsyncWriteExt,
    process::{Child, Command},
    time::{sleep, timeout},
};

pub fn lib_dir() -> PathBuf {
    env::var_os("RMT_LIB")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("lib/ruby_mutation_testing"))
}

#[derive(Debug, Deserialize)]
pub struct Summary {
    pub completed: usize,
    pub skipped: usize,
    pub duration_ms: u64,
}

#[derive(Debug, Default, Deserialize)]
pub struct Response {
    pub summary: Option<Summary>,
    pub baseline_runtime: Option<String>,
    pub selection_guard: Option<String>,
    #[serde(default)]
    pub database_slots: Value,
    pub tests: Vec<Test>,
    #[serde(default)]
    pub probes: std::collections::HashMap<usize, std::collections::BTreeMap<String, u64>>,
    #[serde(default)]
    pub context_groups: std::collections::HashMap<String, String>,
    pub error: Option<String>,
    pub diagnostic: Option<String>,
    #[serde(default)]
    pub compile_error: bool,
    #[serde(skip)]
    pub timeout: Option<Timeout>,
}

#[derive(Debug)]
pub struct Timeout {
    pub elapsed: Duration,
    pub progress: ExampleProgress,
    pub deadline: &'static str,
    pub limit_ms: u64,
}

// Guard the whole group, including when the waiting future is cancelled.
struct Group {
    child: Child,
    pgid: libc::pid_t,
}

impl Group {
    fn spawn(cmd: &mut Command) -> Result<Self> {
        let child = cmd.process_group(0).kill_on_drop(true).spawn()?;
        let pgid = child.id().context("Missing worker PID")?.try_into()?;
        Ok(Self { child, pgid })
    }

    async fn marker(&mut self, marker: &Path) -> Result<()> {
        while !marker.try_exists()? {
            if let Some(status) = self.child.try_wait()? {
                bail!("Ruby preloader exited ({status})");
            }
            sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }

    fn kill(&self) {
        // SAFETY: process_group(0) assigned our child a private group with this PID.
        unsafe {
            libc::killpg(self.pgid, libc::SIGKILL);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
        let _ = self.child.try_wait();
    }
}

#[derive(Clone, Debug)]
pub struct BaselineProgress {
    pub label: String,
    path: PathBuf,
    parallel: usize,
    initial: Option<usize>,
    sample: Option<(Duration, usize)>,
    start: std::time::Instant,
}

pub fn safe_example(id: &str) -> bool {
    static SAFE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
                r"\A(?:rspec:[a-zA-Z0-9_-][a-zA-Z0-9_./-]*\.rb\[[0-9:]+\]|minitest:[a-zA-Z0-9_-][a-zA-Z0-9_./-]*\.rb:[0-9]+)\z",
            ).unwrap()
    });
    id.len() <= 512 && SAFE.is_match(id)
}

impl BaselineProgress {
    pub fn parallel(path: &Path, workers: usize, selected: usize) -> Self {
        Self {
            label: format!("original workers={workers} pass=1/1"),
            path: path.to_owned(),
            parallel: workers,
            initial: Some(selected),
            sample: None,
            start: std::time::Instant::now(),
        }
    }

    pub fn selected(tests: &[Test]) -> usize {
        tests.iter().filter(|t| t.status != "excluded").count()
    }

    pub fn snapshot(&mut self, total: Option<usize>) -> (usize, String, String, String) {
        let mut eta = |done: usize, count: Option<usize>| {
            // Application boot precedes the first completion. Measure between
            // advancing samples, retaining idle time and resetting on retries.
            let elapsed = self.start.elapsed();
            let (before, previous) = self.sample.unwrap_or((elapsed, 0));
            if done != previous {
                self.sample = (done > 0).then_some((elapsed, done));
            }
            crate::report::eta(
                (elapsed - before).as_secs_f64(),
                if previous == 0 {
                    0
                } else {
                    done.saturating_sub(previous)
                },
                count.and_then(|n| n.checked_sub(done)),
            )
        };
        if self.parallel > 0 {
            let completed: usize = (1..=self.parallel)
                .filter_map(|id| {
                    let bytes = fs::read(self.path.join(id.to_string())).ok()?;
                    std::str::from_utf8(bytes.split(|b| *b == b' ').next()?)
                        .ok()?
                        .parse::<usize>()
                        .ok()
                })
                .sum();
            return (
                completed,
                self.initial.unwrap().to_string(),
                String::new(),
                eta(completed, self.initial),
            );
        }
        // A shorter pwrite can leave a partial UTF-8 character after the newline.
        let bytes = fs::read(&self.path).unwrap_or_default();
        let snapshot = String::from_utf8_lossy(&bytes);
        let mut fields = snapshot.lines().next().unwrap_or_default().split(' ');
        let completed = total.or_else(|| fields.next()?.parse().ok()).unwrap_or(0);
        let selected = total
            .or_else(|| fields.next()?.parse().ok())
            .or(self.initial);
        let count = selected.map_or_else(|| "?".into(), |n| n.to_string());
        let last = fields
            .next()
            .filter(|id| total.is_none() && safe_example(id))
            .map_or_else(String::new, |id| format!(" last={id}"));
        (completed, count, last, eta(completed, selected))
    }
}

// Ruby overwrites one JSON line in the private, attempt-specific scratch file.
// The sequence number distinguishes consecutive runs even if the ID is reused.
#[derive(Debug, Default, Deserialize, PartialEq)]
pub struct ExampleProgress {
    pub sequence: usize,
    pub example: Option<String>,
    pub started_ms: Option<u64>,
    #[serde(default)]
    pub bailed: bool,
    pub id: Option<String>,
    pub completed: usize,
    pub duration_ms: u64,
}

pub fn example_progress(path: &Path) -> Option<ExampleProgress> {
    let data = fs::read(path).ok()?;
    serde_json::from_slice(data.split(|b| *b == b'\n').next()?).ok()
}

async fn example_deadline(path: &Path, limit: Option<u64>) -> ExampleProgress {
    let Some(ms) = limit else {
        return std::future::pending().await;
    };
    let mut active = None;
    let mut start = tokio::time::Instant::now();
    loop {
        sleep(Duration::from_millis(5)).await;
        let current = example_progress(path);
        if current != active {
            active = current;
            start = tokio::time::Instant::now();
        } else if let Some(snapshot) = current
            && snapshot.id.is_some()
            && start.elapsed() >= Duration::from_millis(ms)
        {
            return snapshot;
        }
    }
}

pub struct Worker {
    options: Options,
    pub baseline_resources: Vec<(String, String)>,
    pub slot_databases: Value,
    root: PathBuf,
    worker: usize,
    scratch: TempDir,
    bundle_path: Option<PathBuf>,
    parent: Option<Group>,
    seq: u64,
    pub preloaded: usize,
    pub fresh: usize,
}

impl Worker {
    pub fn new(o: &Options, root: &Path, worker: usize) -> Result<Self> {
        // Bundler resolves local settings against its Gemfile. Read them before
        // switching to a workspace that deliberately omits .bundle and installed gems.
        let bundle_path = if root.join("Gemfile").is_file() && !o.in_place {
            let result = std::process::Command::new("ruby")
                .args(["-rbundler", "-e", "path = Bundler.settings.path; print File.expand_path(path.base_path, Bundler.root) unless path.use_system_gems?"])
                .env_remove("STRYKER_DASHBOARD_API_KEY")
                .output().context("Resolving project bundle path")?;
            ensure!(
                result.status.success(),
                "Failed to resolve project bundle path: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            let path = PathBuf::from(String::from_utf8(result.stdout)?);
            path.is_absolute().then_some(path)
        } else {
            None
        };
        // Responses can include private diagnostics even without --runner-log.
        let scratch = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        ensure!(
            crate::owner_only(&fs::File::open(scratch.path())?),
            "Cannot guarantee a private worker directory. Check TMPDIR permissions and inherited ACLs"
        );
        Ok(Self {
            bundle_path,
            options: o.clone(),
            baseline_resources: Vec::new(),
            slot_databases: Value::Null,
            root: root.canonicalize()?,
            worker,
            scratch,
            parent: None,
            seq: 0,
            preloaded: 0,
            fresh: 0,
        })
    }

    fn log(&self, event: &str) -> Result<()> {
        let level = if event.contains("failed") || event.contains("timed out") {
            Level::Warn
        } else {
            Level::Info
        };
        self.options
            .log(level, &format!("worker {}: {event}", self.worker))
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.root)
            .envs(self.baseline_resources.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env("RAILS_ENV", "test")
            .env("RACK_ENV", "test")
            .env("RMT_WORKER", self.worker.to_string())
            .env("PARALLEL_WORKERS", "1")
            .env("DISABLE_SPRING", "1")
            .env_remove("RMT_ACTIVE")
            .env_remove("STRYKER_DASHBOARD_API_KEY");
        if self.root.join("Gemfile").exists() {
            cmd.env("BUNDLE_GEMFILE", self.root.join("Gemfile"));
            if let Some(path) = &self.bundle_path {
                cmd.env("BUNDLE_PATH", path);
            }
        }
        for (name, url) in &self.options.database_urls {
            let key = if name == "primary" {
                "DATABASE_URL".to_owned()
            } else {
                format!("{}_DATABASE_URL", name.to_ascii_uppercase())
            };
            cmd.env(key, url.replace("{worker}", &self.worker.to_string()));
        }
        cmd
    }

    fn prepare(
        &mut self,
        request: &mut Value,
        coverage: Option<&Path>,
        preload: bool,
    ) -> Result<PathBuf> {
        ensure!(request.is_object(), "Expected a Ruby runner request");
        self.seq += 1;
        let output = self.scratch.path().join(format!("{}.json", self.seq));
        request["output"] = json!(output);
        request["worker"] = json!(self.worker);
        if self.worker == 0 && (request["dry_run"] != true || request["baseline_discovery"] == true)
        {
            request["exclude_test"] = json!(self.options.exclude_test);
            request["exclude_tag"] = json!(self.options.exclude_tag);
        }
        request["database_names"] = json!(self.options.database_urls.keys().collect::<Vec<_>>());
        request["shared_read_only"] = json!(self.options.shared_read_only);
        if !self.slot_databases.is_null() {
            request["slot_databases"] = self.slot_databases.clone();
        }
        if request.get("slot_databases").is_some()
            || ((!self.options.shared_read_only.is_empty()
                || env::var_os("DATABASE_URL").is_some())
                && self.options.rails_slots())
        {
            request["rails_slots"] = json!(true);
        }
        request["preload"] = json!(preload);
        request["runner_log"] = json!(self.options.runner_output.is_some());
        if !self.options.plugin.is_empty() {
            let plugins = self
                .options
                .plugin
                .iter()
                .map(std::path::absolute)
                .collect::<std::io::Result<Vec<_>>>()?;
            request["plugins"] = json!(plugins);
        }
        if request["runner"].is_null() {
            request["runner"] = json!(self.options.runner);
        }
        if request["rails"].is_null() {
            request["rails"] =
                json!(self.options.rails || self.root.join("config/environment.rb").is_file());
        }
        if request["bail"].is_null() {
            request["bail"] = json!(
                !self.options.no_bail && request["active"].as_str().is_some_and(|s| !s.is_empty())
            );
        }
        if let Some(dir) = coverage {
            request["coverage_dir"] = json!(std::path::absolute(dir)?);
            request["branches"] = json!(true);
            request["cover_views"] = json!(self.options.cover_views);
        }
        Ok(output)
    }

    fn spawn(&self, request: &Value) -> Result<Group> {
        let path = self.scratch.path().join("request.json");
        fs::write(&path, serde_json::to_vec(request)?)?;
        let mut cmd = if self.root.join("Gemfile").is_file() {
            let mut cmd = self.command("bundle");
            cmd.args(["exec", "ruby"]);
            cmd
        } else {
            self.command("ruby")
        };
        if let Some(log) = &self.options.runner_output {
            cmd.stdout(log.try_clone()?).stderr(log.try_clone()?);
        }
        cmd.args(&self.options.ruby_arg)
            .arg(lib_dir().join("runner.rb"))
            .arg(path);
        if request["preload"] == true {
            // Orphaned job descendants must become waitable by the Ruby parent.
            // Keep them in the same group for timeout and cancellation cleanup.
            #[cfg(target_os = "linux")]
            // SAFETY: this child-only hook invokes a single Linux syscall before exec.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1usize, 0usize, 0usize, 0usize)
                        != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            cmd.stdin(Stdio::piped());
        } else if let Some(active) = request["active"].as_str().filter(|s| !s.is_empty()) {
            cmd.env("RMT_ACTIVE", active);
        }
        Group::spawn(&mut cmd).context("Could not start Ruby runner")
    }

    pub async fn preload(&mut self, mut request: Value) -> Result<()> {
        self.stop();
        request["verbose"] = json!(self.options.verbose);
        let output = self.prepare(&mut request, None, true)?;
        let mut parent = self.spawn(&request)?;
        let ready = output.with_extension("json.ready");
        let started = timeout(
            Duration::from_secs(self.options.baseline_timeout),
            parent.marker(&ready),
        )
        .await;
        if let Ok(Err(e)) = started {
            if let Ok(data) = fs::read(output)
                && let Ok(response) = serde_json::from_slice::<Response>(&data)
                && let Some(message) = response.error
            {
                bail!("Ruby preloader: {message}");
            }
            return Err(e);
        }
        started.context("Ruby preloader startup timed out")??;
        self.log("preloader ready")?;
        self.parent = Some(parent);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.parent = None;
    }

    async fn execute(&mut self, request: &Value, output: &Path) -> Result<Response> {
        let status = if let Some(parent) = &mut self.parent {
            let mut line = serde_json::to_vec(request)?;
            line.push(b'\n');
            parent
                .child
                .stdin
                .as_mut()
                .context("Preloader closed")?
                .write_all(&line)
                .await?;
            parent.marker(&output.with_extension("json.done")).await?;
            None
        } else {
            let mut group = self.spawn(request)?;
            Some(group.child.wait().await?)
        };
        let data =
            match fs::read(output) {
                Ok(data) => data,
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).context("Could not read Ruby runner results");
                }
                Err(e) => match status {
                    Some(s) if s.signal().is_some() => {
                        let hint = if s.signal() == Some(libc::SIGKILL) {
                            ". Check resource limits or external cancellation"
                        } else {
                            ""
                        };
                        bail!("Ruby runner terminated before writing results ({s}){hint}");
                    }
                    Some(s) => return Err(e).context(format!(
                        "Ruby runner exited without results ({s}). Check bundle and Ruby arguments"
                    )),
                    None => return Err(e).context("Ruby child exited without results"),
                },
            };
        let response: Response =
            serde_json::from_slice(&data).context("Invalid runner response")?;
        if let Some(error) = &response.error {
            ensure!(!error.starts_with("Worker child failed:"), "{error}");
        } else if let Some(s) = status {
            ensure!(
                s.success(),
                "Ruby runner failed after reporting results ({s})"
            );
        }
        Ok(response)
    }

    pub async fn baseline(
        &mut self,
        phase: &str,
        pass: &str,
        mut request: Value,
        coverage: Option<&Path>,
        known: Option<&[Test]>,
    ) -> Result<Response> {
        let o = &self.options;
        let limit = o.baseline_timeout.saturating_mul(1000);
        if o.quiet
            || !(o.compact.is_some()
                || o.verbose
                || o.reporter("progress")
                || o.reporter("progress-append-only"))
        {
            return self.run(request, coverage, limit).await;
        }
        let shard = o.shard.as_deref().unwrap_or("1/1");
        let files = request["files"].as_array().unwrap().len();
        let mut progress = BaselineProgress {
            label: format!("{phase} files={files}"),
            sample: None,
            parallel: 0,
            initial: known
                .map(BaselineProgress::selected)
                .or_else(|| request["tests"].as_array().map(Vec::len)),
            path: self.scratch.path().join(format!("progress-{}", self.seq)),
            start: std::time::Instant::now(),
        };
        request["progress"] = json!(progress.path);
        let prefix = format!("shard {shard} baseline {}", progress.label);
        let compact = o.compact.clone();
        if let Some(state) = &compact {
            state.lock().unwrap().baseline = Some(BaselineProgress {
                label: format!("{} pass={pass}", progress.label),
                ..progress.clone()
            });
        }
        let mut show = |status: &str, total: Option<usize>| {
            let (completed, count, last, eta) = progress.snapshot(total);
            let suffix = if status == "running" {
                format!(" eta={eta}")
            } else {
                String::new()
            };
            crate::stderr_line(format!(
                "{prefix} {status} elapsed={:.1}s selected={count} completed={completed}{last}{suffix}",
                progress.start.elapsed().as_secs_f64()
            ))
        };
        if compact.is_none() {
            show("started", None)?;
        }
        let run = self.run(request, coverage, limit);
        tokio::pin!(run);
        loop {
            tokio::select! {
                result = &mut run => {
                    if let Some(state) = &compact {
                        state.lock().unwrap().baseline = None;
                    }
                    let response = result?;
                    if response.timeout.is_some() {
                        show("timed out", None)?;
                    } else if response.error.is_some() {
                        show("failed", None)?;
                    } else if compact.is_none() {
                        show("finished", Some(BaselineProgress::selected(&response.tests)))?;
                    }
                    return Ok(response);
                }
                _ = sleep(Duration::from_secs(10)), if compact.is_none() => show("running", None)?,
            }
        }
    }

    pub async fn run(
        &mut self,
        mut request: Value,
        coverage: Option<&Path>,
        timeout_ms: u64,
    ) -> Result<Response> {
        if coverage.is_some() {
            self.stop();
        }
        for attempt in 0..=self.options.retries {
            let output = self.prepare(&mut request, coverage, false)?;
            let preloaded = self.parent.is_some();
            let limit = request["example_timeout_ms"].as_u64();
            let path = output.with_extension("json.active");
            if let Some(state) = &self.options.compact
                && let Some(tests) = request["tests"].as_array()
                && request["active"].is_string()
            {
                state
                    .lock()
                    .unwrap()
                    .attempt(self.worker, path.clone(), tests.len());
                request["compact"] = json!(true);
            }
            let started = std::time::Instant::now();
            let result = tokio::select! {
                response = self.execute(&request, &output) => Ok(response),
                _ = sleep(Duration::from_millis(timeout_ms)) => Err((example_progress(&path).unwrap_or_default(), None)),
                snapshot = example_deadline(&path, limit) => Err((snapshot, limit)),
            };
            let response = match result {
                Ok(Ok(response)) => response,
                Err((snapshot, deadline)) => {
                    let elapsed = started.elapsed();
                    self.stop();
                    self.log("runner timed out")?;
                    let error = snapshot.id.as_ref().map(|id| match deadline {
                        Some(ms) => format!("Example {id} exceeded {ms} ms"),
                        None => format!("Mutation exceeded time limit during {id}"),
                    });
                    Response {
                        timeout: Some(Timeout {
                            elapsed,
                            progress: snapshot,
                            deadline: if deadline.is_some() {
                                "example"
                            } else {
                                "mutation"
                            },
                            limit_ms: deadline.unwrap_or(timeout_ms),
                        }),
                        error,
                        ..Response::default()
                    }
                }
                Ok(Err(error)) => {
                    self.stop();
                    if attempt < self.options.retries {
                        if let Some(path) = request["progress"].as_str()
                            && Path::new(path).try_exists()?
                        {
                            fs::remove_file(path)?;
                        }
                        self.log("runner failed, retrying in a fresh process")?;
                        continue;
                    }
                    self.log("runner failed, retries exhausted")?;
                    Response {
                        error: Some(format!("{error:#}")),
                        ..Response::default()
                    }
                }
            };
            if preloaded {
                self.preloaded += 1;
            } else {
                self.fresh += 1;
            }
            return Ok(response);
        }
        unreachable!()
    }

    /// Checkers use exit 1 for diagnostics and other failures for broken tooling.
    pub async fn diagnostics(
        &self,
        cmd: &str,
    ) -> Result<std::collections::BTreeMap<String, usize>> {
        let output = self.scratch.path().join("checker.log");
        let file = fs::File::create(&output)?;
        let mut group = Group::spawn(
            self.command("sh")
                .args(["-c", cmd])
                .stderr(file.try_clone()?)
                .stdout(file),
        )?;
        let status = timeout(
            Duration::from_secs(self.options.baseline_timeout),
            group.child.wait(),
        )
        .await
        .context("Project checker timed out")??;
        let mut counts = std::collections::BTreeMap::new();
        if status.success() {
            return Ok(counts);
        }
        ensure!(
            status.code() == Some(1),
            "Project checker failed ({status}). Verify the command and dependencies"
        );
        ensure!(
            fs::metadata(&output)?.len() <= 16 * 1024 * 1024,
            "Checker output exceeds 16 MiB"
        );
        for line in fs::read_to_string(&output)?
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let diagnostic = line.replace(self.root.to_string_lossy().as_ref(), ".");
            *counts.entry(diagnostic).or_default() += 1;
        }
        ensure!(
            !counts.is_empty(),
            "Project checker returned 1 without diagnostics"
        );
        Ok(counts)
    }

    pub async fn shell(&mut self, cmd: &str) -> Result<bool> {
        let mut group = Group::spawn(self.command("sh").args(["-c", cmd]))?;
        let status = timeout(
            Duration::from_secs(self.options.baseline_timeout),
            group.child.wait(),
        )
        .await;
        match status {
            Ok(status) => {
                let status: ExitStatus = status?;
                if !status.success() {
                    self.log(&format!("shell command failed ({status})"))?;
                }
                Ok(status.success())
            }
            Err(_) => {
                self.log("shell command timed out")?;
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn baseline_eta_excludes_initial_application_startup() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let mut progress = BaselineProgress {
            parallel: 0,
            ..BaselineProgress::parallel(file.path(), 1, 141)
        };
        progress.start -= Duration::from_secs(10);
        fs::write(file.path(), b"1 141 first\n")?;
        assert_eq!(progress.snapshot(None).3, "?");
        progress.start -= Duration::from_secs(10);
        fs::write(file.path(), b"41 141 later\n")?;
        // Forty examples in ten seconds with a hundred remaining.
        assert!(matches!(progress.snapshot(None).3.as_str(), "25s" | "26s"));
        fs::write(file.path(), b"2 141 retry\n")?;
        assert_eq!(progress.snapshot(None).3, "?");
        assert_eq!(progress.snapshot(Some(141)).3, "0s");
        Ok(())
    }

    #[test]
    fn parallel_progress_tracks_the_entire_selection() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut progress = BaselineProgress::parallel(dir.path(), 2, 6);
        assert_eq!(progress.snapshot(None).3, "?");
        fs::write(dir.path().join("1"), b"3 3 first\n")?;
        fs::write(dir.path().join("2"), b"1 3 second\n")?;
        progress.start -= Duration::from_secs(12);
        let (done, count, _, eta) = progress.snapshot(None);
        assert_eq!((done, count.as_str()), (4, "6"));
        assert_eq!(eta, "?");
        fs::write(dir.path().join("2"), b"2 3 second\n")?;
        progress.start -= Duration::from_secs(2);
        assert!(matches!(progress.snapshot(None).3.as_str(), "2s" | "3s"));
        fs::write(dir.path().join("2"), b"3 3 last\n")?;
        assert_eq!(progress.snapshot(None).3, "0s");
        Ok(())
    }

    #[test]
    fn worker_responses_require_a_private_directory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let options = Options::try_parse_from(["run", "--runner", "minitest"])?;
        let worker = Worker::new(&options, dir.path(), 1)?;
        let scratch = fs::File::open(worker.scratch.path())?;
        assert_eq!(scratch.metadata()?.permissions().mode() & 0o077, 0);
        scratch.set_permissions(fs::Permissions::from_mode(0o750))?;
        assert!(!crate::owner_only(&scratch));
        Ok(())
    }

    #[tokio::test]
    async fn retries_a_crash_but_not_an_application_failure() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join(".tool-versions"),
            include_str!("../.tool-versions"),
        )?;
        fs::write(
            dir.path().join("sample_test.rb"),
            r#"
            require "minitest/autorun"
            count = File.exist?("runs") ? File.read("runs").to_i : 0
            File.write("runs", count + 1)
            sleep 0.4 unless count.zero? # A stale deadline would interrupt retry startup.
            class RetryTest < Minitest::Test
              def test_value
                exit! 43 if File.read("runs") == "1"
                assert_equal "clean", ENV["RMT_ACTIVE"]
              end
            end
        "#,
        )?;
        let options = Options::try_parse_from(["run", "--runner", "minitest"])?;
        let mut worker = Worker::new(&options, dir.path(), 1)?;
        let response = worker
            .run(
                json!({"active":"bad","files":["sample_test.rb"],"example_timeout_ms":250}),
                None,
                15000,
            )
            .await?;
        assert!(response.error.is_none(), "{response:?}");
        assert_eq!(response.tests[0].status, "failed");
        assert_eq!((worker.preloaded, worker.fresh), (0, 1));
        assert_eq!(fs::read_to_string(dir.path().join("runs"))?, "2");
        Ok(())
    }

    #[tokio::test]
    async fn outer_deadline_keeps_finished_tests_during_teardown() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("job_spec.rb"),
            r#"
            RSpec.describe "job", order: :defined do
              it("passed") { sleep 0.05 }
              it("skipped") { skip }
              after(:context) { sleep 10 }
            end
        "#,
        )?;
        let options = Options::try_parse_from(["run", "--runner", "rspec"])?;
        let mut worker = Worker::new(&options, dir.path(), 1)?;
        let response = worker
            .run(json!({"active":"1","files":["job_spec.rb"]}), None, 2000)
            .await?;
        let timeout = response.timeout.context("Expected outer timeout")?;
        assert_eq!((timeout.deadline, timeout.limit_ms), ("mutation", 2000));
        assert!(timeout.elapsed >= Duration::from_secs(2));
        let snapshot = timeout.progress;
        assert_eq!(snapshot.completed, 1);
        assert!(snapshot.duration_ms >= 45);
        assert_eq!(snapshot.id, None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn preloader_reaps_descendants_before_next_job() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("job_test.rb"),
            r#"
            require "minitest/autorun"
            class JobTest < Minitest::Test
              def test_job
                if ENV.fetch("RMT_ACTIVE") == "spawn"
                  pid = Process.spawn("sleep", "20")
                  File.write("descendant", pid)
                  assert pid.positive?
                else
                  pid = Integer(File.read("descendant"))
                  assert_raises(Errno::ESRCH) { Process.kill(0, pid) }
                end
              end
            end
        "#,
        )?;
        let options = Options::try_parse_from(["run", "--runner", "minitest", "--retries", "0"])?;
        let mut worker = Worker::new(&options, dir.path(), 1)?;
        worker.preload(json!({"files":["job_test.rb"]})).await?;
        for active in ["spawn", "verify"] {
            let response = worker.run(json!({"active":active}), None, 5000).await?;
            assert!(
                response.timeout.is_none() && response.error.is_none(),
                "{response:?}"
            );
            assert_eq!(response.tests[0].status, "passed", "{response:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn times_out_and_stops_the_whole_process_group() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let options = Options::try_parse_from(["run", "--baseline-timeout", "1"])?;
        let mut worker = Worker::new(&options, dir.path(), 1)?;
        assert!(
            !worker
                .shell("(sleep 1.25; echo survived > leaked) & echo started > started; wait")
                .await?
        );
        assert!(dir.path().join("started").exists());
        sleep(Duration::from_millis(500)).await;
        assert!(!dir.path().join("leaked").exists());
        Ok(())
    }
}
