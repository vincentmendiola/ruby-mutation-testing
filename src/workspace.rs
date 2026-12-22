use crate::options::Options;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempDir};

pub fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    if path.exists() {
        tmp.as_file()
            .set_permissions(fs::metadata(path)?.permissions())?
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

pub(crate) fn project_file(root: &Path, file: &str) -> Result<PathBuf> {
    let from = fs::canonicalize(file).with_context(|| file.to_owned())?;
    ensure!(
        from.starts_with(root) && from.is_file(),
        "File escapes project: {file}"
    );
    Ok(from)
}

#[derive(Serialize, Deserialize)]
struct Change {
    path: PathBuf,
    before: String,
    after: String,
}
const JOURNAL: &str = ".ruby-mutation-recovery.json";
pub struct Workspace {
    pub root: PathBuf,
    _temp: Option<TempDir>,
    lock: Option<fs::File>,
}
impl Workspace {
    pub fn new(o: &Options, files: &[String]) -> Result<Self> {
        let cwd = std::env::current_dir()?.canonicalize()?;
        if o.in_place {
            let lock = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(".ruby-mutation-lock")?;
            lock.try_lock()
                .context("Another in-place mutation run is active")?;
            ensure!(
                !Path::new(JOURNAL).try_exists()?,
                "Unrestored source found, use ruby-mutation-testing recover"
            );
            return Ok(Self {
                root: cwd,
                _temp: None,
                lock: Some(lock),
            });
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix(".ruby-mutation-");
        let temp = match &o.temp_dir {
            Some(dir) => {
                fs::create_dir_all(dir)?;
                builder.tempdir_in(dir)?
            }
            None => builder.tempdir()?,
        };
        let root = temp.path().canonicalize()?;
        for file in files {
            let dest = root.join(file);
            let from = project_file(&cwd, file)?;
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::copy(&from, &dest).with_context(|| format!("copying {file}"))?;
        }
        if o.rails {
            fs::create_dir(root.join("log"))?;
            fs::create_dir(root.join("tmp"))?;
        }
        let keep = o.keep_temp;
        if keep {
            eprintln!("Retained workspace {}", root.display());
        }
        Ok(Self {
            root,
            _temp: if keep {
                let _ = temp.keep();
                None
            } else {
                Some(temp)
            },
            lock: None,
        })
    }
    pub fn edit(&self, file: &str, before: &str, after: &str) -> Result<()> {
        let path = self.root.join(file);
        ensure!(
            path.canonicalize()? == path && fs::read(&path)? == before.as_bytes(),
            "Source changed since discovery: {file}"
        );
        if self.lock.is_some() {
            save(
                Path::new(JOURNAL),
                &serde_json::to_vec(&Change {
                    path: PathBuf::from(file),
                    before: before.to_string(),
                    after: after.to_string(),
                })?,
            )?
        }
        save(&path, after.as_bytes())
    }
    pub fn restore(&self, file: &str, before: &str) -> Result<()> {
        if self.lock.is_some() {
            recover_inner()
        } else {
            save(&self.root.join(file), before.as_bytes())
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if self.lock.is_some()
            && Path::new(JOURNAL).exists()
            && let Err(e) = recover_inner()
        {
            eprintln!("Restoration failed: {e:#}. Original saved in {JOURNAL}")
        }
        if let Some(lock) = &self.lock {
            let _ = lock.unlock();
        }
    }
}
fn recover_inner() -> Result<()> {
    let change: Change = serde_json::from_slice(&fs::read(JOURNAL)?)?;
    let cwd = std::env::current_dir()?.canonicalize()?;
    let target = change.path.canonicalize()?;
    ensure!(
        target.starts_with(&cwd) && cwd.join(&change.path) == target,
        "Unsafe recovery path"
    );
    let current = fs::read_to_string(&target)?;
    if current != change.before {
        ensure!(
            current == change.after,
            "File edited during run, preserving both versions"
        );
        save(&target, change.before.as_bytes())?;
    }
    fs::remove_file(JOURNAL)?;
    Ok(())
}
pub fn recover() -> Result<()> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(".ruby-mutation-lock")?;
    lock.try_lock().context("In-place run still active")?;
    recover_inner()
}
