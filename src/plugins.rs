//! Ruby hosts own user extensions. Return ignore reasons over a separate
//! file so plugin output cannot corrupt the CLI or editor protocol.
use crate::{options::Options, process::lib_dir};
use anyhow::{Context, Result, ensure};
use ruby_mutation_testing::mutate::Mutation;
use serde::Serialize;
use serde_json::Value;
use std::{
    io::BufReader,
    path::Path,
    process::{Command, Stdio},
};

#[derive(Serialize)]
struct Invocation<'a, T> {
    paths: &'a [std::path::PathBuf],
    timeout: u64,
    hook: &'a str,
    arguments: T,
}

fn call(o: &Options, hook: &str, arguments: impl Serialize) -> Result<Value> {
    let output = tempfile::NamedTempFile::new()?;
    let mut ruby = if Path::new("Gemfile").is_file() {
        let mut bundle = Command::new("bundle");
        bundle.args(["exec", "ruby"]);
        bundle
    } else {
        Command::new("ruby")
    };
    let mut child = ruby
        .args(&o.ruby_arg)
        .arg(lib_dir().join("plugins.rb"))
        .arg(output.path())
        .env("RAILS_ENV", "test")
        .env("RACK_ENV", "test")
        .env_remove("RMT_ACTIVE")
        .env_remove("STRYKER_DASHBOARD_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .context("starting Ruby extension host")?;
    let input = Invocation {
        paths: &o.plugin,
        timeout: o.baseline_timeout,
        hook,
        arguments,
    };
    let write = serde_json::to_writer(child.stdin.take().unwrap(), &input);
    let status = child.wait()?;
    ensure!(status.success(), "{hook} plugin failed ({status})");
    write?;
    Ok(serde_json::from_reader(BufReader::new(output))?)
}

pub fn ignore(o: &Options, path: &str, source: &str, edits: &mut [Mutation]) -> Result<()> {
    if o.plugin.is_empty() || edits.is_empty() {
        return Ok(());
    }
    let reasons: Vec<Option<String>> =
        serde_json::from_value(call(o, "ignore", (path, source, &*edits))?)?;
    ensure!(
        reasons.len() == edits.len(),
        "plugin returned incorrect number of decisions"
    );
    for (edit, reason) in edits.iter_mut().zip(reasons) {
        if edit.ignored.is_none() {
            edit.ignored = reason
        }
    }
    Ok(())
}

pub fn report(o: &Options, report: &Value) -> Result<()> {
    if !o.plugin.is_empty() {
        call(o, "report", report)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_extensions_can_ignore_and_report() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("custom.rb");
        let report_path = dir.path().join("summary");
        std::fs::write(
            &path,
            r#"
          class ProjectHooks
            def ignore(path, source, edit)
              "project policy" if path=="x.rb" && source=="true" && edit.fetch("operator")=="BooleanLiteral"
            end
            def report(result)
              puts "ordinary stdout"
              File.write(File.join(__dir__,"summary"), result.fetch("message"))
            end
          end
          RubyMutationTesting.register("project", ProjectHooks.new)
        "#,
        )?;
        let o = Options::parse_options(vec!["--plugin".into(), path.display().to_string()])?;
        let mut edits = ruby_mutation_testing::mutate::generate("x.rb", "true", false)?;
        ignore(&o, "x.rb", "true", &mut edits)?;
        assert_eq!(edits[0].ignored.as_deref(), Some("project policy"));
        report(&o, &serde_json::json!({"message":"ok"}))?;
        assert_eq!(std::fs::read_to_string(report_path)?, "ok");
        Ok(())
    }
}
