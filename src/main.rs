mod cache;
mod engine;
mod options;
mod plugins;
mod process;
mod project;
mod report;
mod server;
mod workspace;

use anyhow::{Context, Result, bail, ensure};
use clap::CommandFactory;
use options::{CONFIG, Options};
use project::Site;
use ruby_mutation_testing::Test;
use serde_json::{Value, json};
use std::{env, fs, io::Write, path::Path, process::ExitCode};

fn document(o: &Options, sites: &[Site], tests: &[Test]) -> Value {
    let mut result = json!({"schemaVersion":"2.0","thresholds":{"high":o.high,"low":o.low},
        "framework":{"name":"ruby-mutation-testing","version":env!("CARGO_PKG_VERSION")},
        "config":{"runner":o.runner,"rails":o.rails,"coverage":o.coverage,"pr":o.pr},"files":{},"testFiles":{}});
    for site in sites {
        let file = &mut result["files"][site.path.as_ref()];
        if file.is_null() {
            *file = json!({"language":if site.path.ends_with(".erb"){"erb"}else{"ruby"},"source":site.source.as_ref(),"mutants":[]});
        }
        file["mutants"]
            .as_array_mut()
            .unwrap()
            .push(site.record.clone());
    }
    for test in tests {
        let entry = &mut result["testFiles"][&test.file];
        if entry.is_null() {
            *entry = json!({"tests":[]})
        }
        entry["tests"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":test.id,"name":test.name,
            "location":{"start":{"line":test.line,"column":1}}}));
    }
    result
}

fn root() -> Result<()> {
    let cwd = env::current_dir()?;
    for dir in cwd.ancestors() {
        if [CONFIG, "Gemfile", ".git", "config/application.rb"]
            .iter()
            .any(|f| dir.join(f).exists())
            || ["lib", "app", "test", "spec"]
                .iter()
                .filter(|f| dir.join(f).is_dir())
                .count()
                >= 2
        {
            env::set_current_dir(dir)?;
            break;
        }
    }
    Ok(())
}

async fn execute() -> Result<bool> {
    let mut args: Vec<_> = env::args().skip(1).collect();
    let action = if args.first().is_some_and(|s| !s.starts_with('-')) {
        args.remove(0)
    } else {
        "run".into()
    };
    if matches!(args.first().map(String::as_str), Some("-V" | "--version")) {
        println!("ruby-mutation-testing {}", env!("CARGO_PKG_VERSION"));
        return Ok(true);
    }
    if action == "help" || args.iter().any(|s| s == "--help" || s == "-h") {
        println!(
            "ruby-mutation-testing [init|discover|run|recover|serve stdio|serve socket] [--config PATH] [OPTIONS]\n"
        );
        Options::command().print_long_help()?;
        return Ok(true);
    }
    root()?;
    match action.as_str() {
        "serve" => {
            server::serve(args).await?;
            return Ok(true);
        }
        "recover" => {
            ensure!(args.is_empty(), "recover takes no arguments");
            workspace::recover()?;
            return Ok(true);
        }
        "run" | "discover" | "init" => {}
        _ => bail!("Unknown subcommand {action}"),
    }
    let mut o = Options::parse_options(args)?;
    if action == "init" {
        let mut config = json!({"version":1,"coverage":"per-test","reporters":["clear-text","progress","html","json"]});
        if let Some(r) = o.runner {
            config["runner"] = json!(r)
        }
        let mut file = fs::File::create_new(CONFIG)
            .context("Cannot initialize without overwriting configuration")?;
        writeln!(file, "{}", serde_json::to_string_pretty(&config)?)?;
        println!("Created {CONFIG}. Preview changes with ruby-mutation-testing discover.");
        return Ok(true);
    }
    if let Some(path) = &o.log_file
        && let Some(dir) = path.parent()
    {
        fs::create_dir_all(dir)?
    }
    ensure!(
        !Path::new(".ruby-mutation-recovery.json").exists(),
        "Unrestored edits found. Run ruby-mutation-testing recover first."
    );
    let project = project::discover(&mut o)?;
    if action == "discover" {
        let mut result = document(&o, &project.sites, &[]);
        result["testPaths"] = json!(project.tests);
        result["runtime"] = json!(project.runtime);
        println!("{result}");
        return Ok(true);
    }
    if let Some(path) = &o.runner_log {
        use std::os::unix::fs::OpenOptionsExt;
        let path = std::path::absolute(path)?;
        let dir = path
            .parent()
            .context("Missing runner log directory")?
            .canonicalize()?;
        ensure!(
            !dir.starts_with(fs::canonicalize(".")?),
            "--runner-log must be outside the project"
        );
        let file = fs::OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(path.file_name().context("Missing runner log filename")?))
            .context("Cannot create private runner log")?;
        o.runner_output = Some(file.into());
    }
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result=engine::run(o,project)=>result,
        _=tokio::signal::ctrl_c()=>bail!("Interrupted"),
        _=terminate.recv()=>bail!("Terminated"),
    }
}
#[tokio::main]
async fn main() -> ExitCode {
    match execute().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("ruby-mutation-testing: {e:#}");
            ExitCode::from(2)
        }
    }
}
