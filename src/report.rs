use crate::options::Options;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::Path,
    process::{Command, Stdio},
};

fn mutants(file: &Value) -> &[Value] {
    file["mutants"].as_array().map_or(&[], Vec::as_slice)
}

fn percentage<'a>(items: impl Iterator<Item = &'a Value>) -> Option<f64> {
    let mut detected = 0;
    let mut missed = 0;
    for item in items {
        match item["status"].as_str() {
            Some("Killed" | "Timeout") => detected += 1,
            Some("Survived" | "NoCoverage") => missed += 1,
            _ => {}
        }
    }
    if detected + missed == 0 {
        return None;
    }
    Some(100.0 * detected as f64 / (detected + missed) as f64)
}

pub fn score(report: &Value) -> Option<f64> {
    percentage(
        report["files"]
            .as_object()
            .into_iter()
            .flat_map(|files| files.values())
            .flat_map(mutants),
    )
}

fn save(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(data.as_ref())?;
    temp.persist(path)
        .with_context(|| format!("Writing {}", path.display()))?;
    Ok(())
}

pub fn event(o: &Options, index: usize, name: &str, payload: &Value) -> Result<()> {
    if o.reporter("event-recorder") {
        let dir = o
            .event_dir
            .clone()
            .unwrap_or_else(|| o.output.join("events"));
        save(
            &dir.join(format!("{index:05}-{name}.json")),
            serde_json::to_vec(payload)?,
        )?;
    }
    Ok(())
}

pub fn progress(
    o: &Options,
    file: &str,
    mutant: &Value,
    completed: usize,
    total: usize,
) -> Result<()> {
    if o.reporter("event-recorder") {
        let mut payload = mutant.clone();
        payload["fileName"] = json!(file);
        event(o, completed + 1, "onMutantTested", &payload)?;
    }
    if o.quiet {
        return Ok(());
    }
    let status = mutant["status"].as_str().unwrap_or_default();
    if o.reporter("dots") {
        eprint!(
            "{}",
            match status {
                "Killed" => ".",
                "Timeout" => "T",
                "Survived" => "S",
                "RuntimeError" => "E",
                "NoCoverage" => "N",
                _ => "-",
            }
        );
    }
    if o.reporter("progress-append-only") || o.reporter("progress") && !io::stderr().is_terminal() {
        eprintln!("[{completed}/{total}] {status} {}", file.escape_default());
    } else if o.reporter("progress") {
        eprint!("\r[{completed}/{total}] mutations tested");
    }
    Ok(())
}

fn dashboard(o: &Options, report: &Value, value: Option<f64>) -> Result<()> {
    ensure!(
        !o.score_only || value.is_some(),
        "Cannot upload a score without valid mutations"
    );
    let project = o
        .dashboard_project
        .clone()
        .or_else(|| {
            env::var("GITHUB_REPOSITORY")
                .ok()
                .map(|r| format!("github.com/{r}"))
        })
        .context("Specify --dashboard-project")?;
    let version = o
        .dashboard_version
        .clone()
        .or_else(|| env::var("GITHUB_HEAD_REF").ok().filter(|s| !s.is_empty()))
        .or_else(|| env::var("GITHUB_REF_NAME").ok())
        .context("Specify --dashboard-version")?;
    let mut cmd = Command::new("ruby");
    cmd.args([
        "-e",
        include_str!("dashboard.rb"),
        "--",
        &o.dashboard_url,
        &project,
        &version,
    ]);
    if let Some(module) = &o.dashboard_module {
        cmd.arg(module);
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let payload = if o.score_only {
        &json!({"mutationScore":value})
    } else {
        report
    };
    let write = serde_json::to_writer(child.stdin.take().unwrap(), payload);
    ensure!(child.wait()?.success(), "Dashboard upload failed");
    write?;
    Ok(())
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn details(m: &Value) -> String {
    let start = &m["location"]["start"];
    format!(
        "{}:{} {} {} → {} {}",
        start["line"],
        start["column"],
        m["status"].as_str().unwrap_or_default(),
        m["mutatorName"].as_str().unwrap_or_default(),
        m["replacement"],
        m["statusReason"].as_str().unwrap_or_default()
    )
}

pub fn finish(o: &Options, report: &Value) -> Result<bool> {
    let files = report["files"]
        .as_object()
        .context("Missing report files")?;
    let value = score(report);
    let passed = o
        .threshold
        .is_none_or(|threshold| value.is_some_and(|v| v >= threshold));
    if !o.quiet && (o.reporter("dots") || o.reporter("progress") && io::stderr().is_terminal()) {
        eprintln!();
    }
    if o.reporter("json") {
        save(
            &o.json_file
                .clone()
                .unwrap_or_else(|| o.output.join("mutation.json")),
            serde_json::to_vec_pretty(report)?,
        )?;
    }
    let count = files.values().map(|f| mutants(f).len()).sum::<usize>();
    event(o, count + 2, "onMutationTestReportReady", report)?;
    let text = o.reporter("clear-text") && !o.quiet;
    let html = o.reporter("html");
    if text || html {
        let label = |n: Option<f64>| n.map_or_else(|| "N/A".to_string(), |v| format!("{v:.2}%"));
        let title = format!("Mutation score {} · {count} mutants", label(value));
        let mut page = format!(
            r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{title}</title><style>body{{font:1rem/1.6 system-ui;margin:4% auto;max-width:70rem;padding:1rem;color:#172638}}summary{{cursor:pointer;font-weight:bold}}details{{padding:1rem;border-bottom:1px solid #ccc}}pre{{white-space:pre-wrap;overflow-wrap:anywhere;background:#f1f5fa;padding:1em}}</style><h1>{title}</h1>"#
        );
        for (path, file) in files {
            let items = mutants(file);
            let pct = percentage(items.iter());
            if text && !(o.skip_full && pct == Some(100.)) {
                if !o.hide_score_table {
                    println!(
                        "{:>7}  {}  {}",
                        label(pct),
                        items.len(),
                        path.escape_default()
                    );
                }
                if !o.hide_mutants {
                    for m in items {
                        if !o.verbose
                            && matches!(
                                m["status"].as_str(),
                                Some("Killed" | "Timeout" | "Ignored")
                            )
                        {
                            continue;
                        }
                        println!("  {}:{}", path.escape_default(), details(m).escape_debug());
                        if !o.hide_tests && o.log_tests {
                            for key in ["coveredBy", "killedBy"] {
                                if let Some(ids) = m[key].as_array() {
                                    println!(
                                        "    {key}: {}",
                                        json!(&ids[..ids.len().min(o.max_tests_to_log)])
                                    );
                                }
                            }
                        }
                    }
                }
            }
            if html {
                page.push_str(&format!(
                    "<details><summary>{} · {} · {} mutants</summary><ol>",
                    label(pct),
                    html_escape(path),
                    items.len()
                ));
                for m in items {
                    page.push_str(&format!(
                        "<li><code>{}</code><br>Covered by {} · Killed by {}</li>",
                        html_escape(&details(m)),
                        html_escape(&m["coveredBy"].to_string()),
                        html_escape(&m["killedBy"].to_string())
                    ));
                }
                page.push_str("</ol><pre>");
                for (line, source) in file["source"]
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .enumerate()
                {
                    page.push_str(&format!("{:4}  {}\n", line + 1, html_escape(source)));
                }
                page.push_str("</pre></details>");
            }
        }
        if text {
            let color = if value.is_none() {
                0
            } else if value >= Some(o.high) {
                32
            } else if value >= Some(o.low) {
                33
            } else {
                31
            };
            let icon = if !o.emojis || value.is_none() {
                ""
            } else if passed {
                "✅ "
            } else {
                "❌ "
            };
            if !o.no_color && io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none() {
                println!("\x1b[{color}m{icon}{title}\x1b[0m");
            } else {
                println!("{icon}{title}");
            }
        }
        if html {
            page.push_str("</html>");
            save(
                &o.html_file
                    .clone()
                    .unwrap_or_else(|| o.output.join("mutation.html")),
                page,
            )?;
        }
    }
    if o.reporter("dashboard") {
        dashboard(o, report, value)?;
    }
    Ok(passed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn threshold_and_reporters_use_the_same_mutants() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut o = Options::try_parse_from([
            "rmt",
            "--reporters",
            "json,html,event-recorder",
            "--threshold",
            "50",
        ])?;
        o.output = temp.path().to_owned();
        let items: Vec<_> = [
            "Killed",
            "Timeout",
            "Survived",
            "NoCoverage",
            "Ignored",
            "CompileError",
            "RuntimeError",
        ]
        .iter()
        .enumerate()
        .map(|(i, status)| json!({"id":i,"status":status,"replacement":"</code><script>"}))
        .collect();
        let report = json!({"files":{"a.rb":{"source":"<script>","mutants":items}}});
        progress(&o, "a.rb", &items[0], 1, items.len())?;
        assert!(finish(&o, &report)?);
        assert_eq!(score(&report), Some(50.));
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(o.output.join("mutation.json"))?)?,
            report
        );
        let html = fs::read_to_string(o.output.join("mutation.html"))?;
        assert!(html.contains("&lt;script&gt;") && !html.contains("<script>"));
        assert!(o.output.join("events/00002-onMutantTested.json").exists());
        assert!(
            o.output
                .join("events/00009-onMutationTestReportReady.json")
                .exists()
        );
        o.threshold = Some(50.01);
        assert!(!finish(&o, &report)?);
        let empty = json!({"files":{"b.rb":{"mutants":[{"status":"Ignored"}]}}});
        assert_eq!(score(&empty), None);
        assert!(!finish(&o, &empty)?);
        assert!(fs::read_to_string(o.output.join("mutation.html"))?.contains("Mutation score N/A"));
        o.threshold = None;
        assert!(finish(&o, &empty)?);
        Ok(())
    }
}
