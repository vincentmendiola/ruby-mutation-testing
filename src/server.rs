//! Mutation Server Protocol 0.4. Keep diagnostics and Ruby subprocess output
//! separate from the Content-Length framed JSON-RPC channel.
use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{net::IpAddr, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{self, AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
};

#[derive(Clone, Copy, ValueEnum)]
enum Channel {
    Stdio,
    Socket,
}
#[derive(Parser)]
#[command(name = "ruby-mutation-testing serve")]
struct Server {
    #[arg(value_enum)]
    channel: Channel,
    #[arg(long, default_value_t = 0)]
    port: u16,
    #[arg(long, default_value = "localhost")]
    address: String,
    #[arg(last = true)]
    args: Vec<String>,
}

pub async fn serve(args: Vec<String>) -> Result<()> {
    let server = Server::try_parse_from(std::iter::once("serve".into()).chain(args))?;
    match server.channel {
        Channel::Stdio => session(BufReader::new(io::stdin()), io::stdout(), &server.args).await,
        Channel::Socket => {
            let host: IpAddr = if server.address == "localhost" {
                "127.0.0.1".parse()?
            } else {
                server.address.parse()?
            };
            ensure!(host.is_loopback(), "editor sockets must bind to loopback");
            let listener = TcpListener::bind((host, server.port)).await?;
            eprintln!("Mutation server listening on {}", listener.local_addr()?);
            loop {
                let (stream, _) = listener.accept().await?;
                let (reader, writer) = stream.into_split();
                if let Err(e) = session(BufReader::new(reader), writer, &server.args).await {
                    eprintln!("editor connection closed: {e:#}")
                }
            }
        }
    }
}

async fn frame(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Vec<u8>>> {
    let mut length = None;
    let mut remaining = 8192;
    loop {
        let mut line = String::new();
        let n = (&mut *input).take(remaining).read_line(&mut line).await?;
        if n == 0 && remaining == 8192 {
            return Ok(None);
        }
        ensure!(
            n != 0 && line.ends_with("\r\n"),
            "invalid or oversized protocol header"
        );
        remaining -= n as u64;
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.split_once(':').context("invalid protocol header")?;
        if key.eq_ignore_ascii_case("Content-Length") {
            ensure!(length.is_none(), "duplicate Content-Length");
            length = Some(value.trim().parse::<usize>()?);
        }
    }
    let size = length.context("missing Content-Length")?;
    ensure!(size <= 64 * 1024 * 1024, "frame exceeds 64 MiB");
    let mut data = vec![0; size];
    input.read_exact(&mut data).await?;
    Ok(Some(data))
}

async fn send(out: &mut (impl AsyncWrite + Unpin), message: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(message)?;
    out.write_all(format!("Content-Length: {}\r\n\r\n", bytes.len()).as_bytes())
        .await?;
    out.write_all(&bytes).await?;
    out.flush().await?;
    Ok(())
}

#[derive(Deserialize)]
struct Position {
    line: u32,
    column: u32,
}
#[derive(Deserialize)]
struct Range {
    start: Position,
    end: Position,
}
#[derive(Deserialize)]
struct Target {
    path: String,
    range: Option<Range>,
}

fn project_path(path: &str) -> Result<String> {
    ensure!(!path.is_empty(), "empty path");
    let file = Path::new(path)
        .canonicalize()
        .with_context(|| format!("missing path {path}"))?;
    let relative = file
        .strip_prefix(std::env::current_dir()?.canonicalize()?)
        .context("path outside project")?
        .to_str()
        .context("invalid path")?;
    ensure!(
        !relative.contains([
            ',', '!', '*', '?', '[', ']', '{', '}', ':', '\\', '\n', '\r'
        ]),
        "path contains unsupported pattern characters"
    );
    Ok(relative.to_owned())
}

impl Target {
    fn pattern(self) -> Result<String> {
        let file = project_path(&self.path)?;
        if self.path.ends_with('/') {
            ensure!(self.range.is_none(), "cannot select range in directory");
            return Ok(if file.is_empty() {
                "**/*".to_string()
            } else {
                format!("{file}/**/*")
            });
        }
        ensure!(
            Path::new(&file).is_file(),
            "directory paths must end with /"
        );
        let Some(Range { start, end }) = self.range else {
            return Ok(file);
        };
        ensure!(
            start.line > 0
                && start.column > 0
                && end.column > 0
                && (start.line, start.column) < (end.line, end.column),
            "expected a nonempty one-based range"
        );
        // MSP columns are one-based and end-exclusive. CLI columns are
        // zero-based and inclusive. Column 1 ends before the whole last line.
        let last = if end.column == 1 {
            (end.line - 1).to_string()
        } else {
            format!("{}:{}", end.line, end.column - 2)
        };
        Ok(format!("{file}:{}:{}-{last}", start.line, start.column - 1))
    }
}

fn error(id: &Value, code: i32, msg: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}})
}

async fn session(
    mut input: impl AsyncBufRead + Unpin,
    mut out: impl AsyncWrite + Unpin,
    options: &[String],
) -> Result<()> {
    let mut config = None;
    while let Some(data) = frame(&mut input).await? {
        let Ok(req) = serde_json::from_slice::<Value>(&data) else {
            send(&mut out, &error(&Value::Null, -32700, "parse error")).await?;
            continue;
        };
        let id = &req["id"];
        if req["jsonrpc"] != "2.0"
            || !req["method"].is_string()
            || !(id.is_null() || id.is_number() || id.is_string())
        {
            send(&mut out, &error(&Value::Null, -32600, "invalid request")).await?;
            continue;
        }
        let params = &req["params"];
        let response = match req["method"].as_str().unwrap() {
            _ if !params.is_null() && !params.is_object() => {
                error(id, -32602, "expected object params")
            }
            "configure" => {
                let path = params
                    .get("configFilePath")
                    .map(|p| project_path(p.as_str().context("expected config path")?))
                    .transpose();
                match path {
                    Err(e) => error(id, -32602, &e.to_string()),
                    Ok(path) => {
                        config = path;
                        json!({"jsonrpc":"2.0","id":id,"result":{"version":"0.4.0"}})
                    }
                }
            }
            "discover" | "mutationTest" => {
                let run = req["method"] == "mutationTest";
                match targets(params, run) {
                    Err(e) => error(id, -32602, &e.to_string()),
                    Ok(targets) => {
                        match execute(
                            run,
                            targets,
                            options,
                            config.as_deref(),
                            &mut input,
                            &mut out,
                        )
                        .await
                        {
                            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                            Err(e) => error(id, -32603, &format!("{e:#}")),
                        }
                    }
                }
            }
            _ => error(id, -32601, "method not found"),
        };
        if req.get("id").is_some() {
            send(&mut out, &response).await?
        }
    }
    Ok(())
}

#[derive(Default)]
struct Selection {
    patterns: Option<Vec<String>>,
    ids: Vec<String>,
}

fn targets(params: &Value, run: bool) -> Result<Selection> {
    if run && let Some(mutants) = params.get("mutants") {
        let mut paths = Vec::new();
        let mut ids = Vec::new();
        for (file, group) in mutants.as_object().context("expected mutants by file")? {
            let path = Target {
                path: file.clone(),
                range: None,
            }
            .pattern()?;
            let items = group["mutants"]
                .as_array()
                .context("expected mutant list")?;
            if items.is_empty() {
                continue;
            }
            paths.push(path);
            for item in items {
                let id = item["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("missing mutation id")?;
                ids.push(id.to_owned());
            }
        }
        return Ok(Selection {
            patterns: Some(paths),
            ids,
        });
    }
    let patterns = params
        .get("files")
        .map(|files| {
            serde_json::from_value::<Vec<Target>>(files.clone())?
                .into_iter()
                .map(Target::pattern)
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    Ok(Selection {
        patterns,
        ids: vec![],
    })
}

async fn progress(out: &mut (impl AsyncWrite + Unpin), path: &str, mutant: &Value) -> Result<()> {
    send(out,&json!({"jsonrpc":"2.0","method":"reportMutationTestProgress","params":{"files":{(path):{"mutants":[mutant]}}}})).await
}

#[cfg(target_os = "macos")]
fn worker_pids(pid: i32) -> Vec<i32> {
    // The CLI caps concurrency at 1024, plus helpers for setup and teardown.
    let mut children = vec![0i32; 2048];
    // SAFETY: the buffer is writable for exactly the supplied byte count.
    let count = unsafe {
        libc::proc_listchildpids(
            pid,
            children.as_mut_ptr().cast(),
            std::mem::size_of_val(children.as_slice()) as i32,
        )
    };
    children.truncate(count.max(0) as usize);
    children
}

#[cfg(not(target_os = "macos"))]
fn worker_pids(pid: i32) -> Vec<i32> {
    // Linux lists children separately for each Tokio runtime thread.
    let mut children = Vec::new();
    if let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for task in tasks.flatten() {
            if let Ok(ids) = std::fs::read_to_string(task.path().join("children")) {
                children.extend(
                    ids.split_whitespace()
                        .filter_map(|id| id.parse::<i32>().ok()),
                );
            }
        }
    }
    children
}

async fn stop_run(process: &mut tokio::process::Child) -> Result<()> {
    let Some(pid) = process.id().map(|pid| pid as i32) else {
        return Ok(());
    };
    // SAFETY: the unreaped CLI belongs to this request. Its TERM handler
    // drops the workspace (restoring in-place sources) and worker guards.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    if let Ok(status) = tokio::time::timeout(Duration::from_secs(3), process.wait()).await {
        status?;
        return Ok(());
    }
    // Freeze a stuck CLI before enumerating independent Ruby worker groups.
    unsafe {
        libc::kill(pid, libc::SIGSTOP);
    }
    for child in worker_pids(pid) {
        // SAFETY: only signal direct children leading private groups.
        unsafe {
            if child > 1 && libc::getpgid(child) == child {
                libc::killpg(child, libc::SIGKILL);
            }
        }
    }
    tokio::time::timeout(Duration::from_secs(2), process.kill()).await??;
    Ok(())
}

async fn execute(
    run: bool,
    selection: Selection,
    options: &[String],
    config: Option<&str>,
    input: &mut (impl AsyncBufRead + Unpin),
    out: &mut (impl AsyncWrite + Unpin),
) -> Result<Value> {
    if selection.patterns.as_ref().is_some_and(Vec::is_empty) {
        return Ok(json!({"files":{}}));
    }
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg(if run { "run" } else { "discover" })
        .args(options)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    if let Some(path) = config {
        cmd.args(["--config", path]);
    }
    for pattern in selection.patterns.into_iter().flatten() {
        cmd.arg(format!("--mutate={pattern}"));
    }
    let temp = tempfile::tempdir()?;
    let report = temp.path().join("report.json");
    if run {
        cmd.args(["--reporters", "json", "--json-file"])
            .arg(&report);
        if !selection.ids.is_empty() {
            cmd.env("RMT_EDITOR_IDS", serde_json::to_string(&selection.ids)?);
        }
        cmd.env("RMT_EDITOR_PROGRESS", "1");
    }
    let mut process = cmd.spawn()?;
    let mut stdout = BufReader::new(process.stdout.take().context("missing child output")?);
    let mut emitted = std::collections::HashSet::new();
    let mut files;
    if run {
        let monitor = async {
            let mut lines = stdout.lines();
            while let Some(line) = lines.next_line().await? {
                if let Ok(event) = serde_json::from_str::<Value>(&line)
                    && let Some(path) = event["file"].as_str()
                    && let Some(id) = event["mutant"]["id"].as_str()
                {
                    emitted.insert((path.to_string(), id.to_string()));
                    progress(out, path, &event["mutant"]).await?;
                } else {
                    eprintln!("{line}")
                }
            }
            let status = process.wait().await?;
            Ok::<_, anyhow::Error>(status)
        };
        let disconnect = async {
            if !input.fill_buf().await?.is_empty() {
                // Leave pipelined requests in the buffer for the next frame.
                std::future::pending::<()>().await;
            }
            anyhow::bail!("editor disconnected")
        };
        let status = match tokio::select! {
            result = monitor => result,
            result = disconnect => result,
        } {
            Ok(status) => status,
            Err(err) => {
                stop_run(&mut process).await?;
                return Err(err);
            }
        };
        ensure!(
            matches!(status.code(), Some(0 | 1)) && report.is_file(),
            "mutation testing stopped ({status}), see stderr"
        );
        files = serde_json::from_slice::<Value>(&std::fs::read(report)?)?["files"].take();
    } else {
        let mut data = Vec::new();
        stdout.read_to_end(&mut data).await?;
        let status = process.wait().await?;
        ensure!(status.success(), "discovery failed ({status}), see stderr");
        files = serde_json::from_slice::<Value>(&data)?["files"].take();
    }
    let mut discovered = serde_json::Map::new();
    for (path, file) in files.as_object_mut().context("missing report files")? {
        let mutants = file["mutants"].take();
        if run {
            for mutant in mutants.as_array().context("invalid results")? {
                let id = mutant["id"].as_str().context("missing mutant ID")?;
                if !selection.ids.is_empty() && !selection.ids.iter().any(|s| s == id) {
                    continue;
                }
                if !emitted.contains(&(path.clone(), id.to_string())) {
                    progress(out, path, mutant).await?;
                }
            }
        } else {
            discovered.insert(path.to_string(), json!({"mutants":mutants}));
        }
    }
    Ok(json!({"files":discovered}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stuck_run_loses_its_private_worker_group() -> Result<()> {
        let mut child = Command::new("ruby")
            .args([
                "-e",
                r#"
            trap("TERM", "IGNORE")
            STDOUT.sync = true
            puts Process.spawn("sleep", "15", pgroup: true)
            sleep 15
        "#,
            ])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .await?;
        let worker = line.trim().parse::<i32>()?;
        assert!(worker_pids(child.id().unwrap() as i32).contains(&worker));
        stop_run(&mut child).await?;
        tokio::time::timeout(Duration::from_secs(2), async {
            // SAFETY: signal zero only checks liveness.
            while unsafe { libc::kill(worker, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn framed_session_is_reusable() {
        let mut requests = vec![];
        for req in [
            json!({"jsonrpc":"2.0","method":"configure","id":"é"}),
            json!({"jsonrpc":"2.0","method":"discover","id":2,"params":{"files":[]}}),
            json!({"jsonrpc":"2.0","method":"discover","id":3,"params":{"files":"bad"}}),
            json!({"jsonrpc":"2.0","method":"unknown","id":4}),
            json!({"jsonrpc":"2.0","method":"configure"}),
            json!({"jsonrpc":"2.0","method":"mutationTest","id":5,"params":{"mutants":{}}}),
        ] {
            send(&mut requests, &req).await.unwrap()
        }
        let mut replies = Vec::new();
        session(&requests[..], &mut replies, &[]).await.unwrap();
        let mut input = &replies[..];
        let mut messages = vec![];
        while let Some(data) = frame(&mut input).await.unwrap() {
            messages.push(serde_json::from_slice::<Value>(&data).unwrap());
        }
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0]["result"]["version"], "0.4.0");
        assert_eq!(messages[0]["id"], "é");
        assert_eq!(messages[1]["result"]["files"], json!({}));
        assert_eq!(messages[2]["error"]["code"], -32602);
        assert_eq!(messages[3]["error"]["code"], -32601);
        assert_eq!(messages[4]["id"], 5);
    }
    #[tokio::test]
    async fn rejects_malformed_and_truncated_frames() {
        for message in [
            "Content-Length: 1\r\nContent-Length: 0\r\n\r\nx",
            "Content-Length: 67108865\r\n\r\n",
            "Content-Length: 8\r\n\r\nx",
        ] {
            assert!(frame(&mut message.as_bytes()).await.is_err());
        }
    }
    #[test]
    fn exclusive_end_and_mutant_precedence() {
        let files = json!({"files":[{"path":"src/"},{"path":"src/server.rs","range":{"start":{"line":2,"column":3},"end":{"line":2,"column":6}}},{"path":"src/server.rs","range":{"start":{"line":2,"column":1},"end":{"line":5,"column":1}}}]});
        assert_eq!(
            targets(&files, false).unwrap().patterns.unwrap(),
            ["src/**/*", "src/server.rs:2:2-2:4", "src/server.rs:2:0-4"]
        );
        let specific = json!({"files":[],"mutants":{"src/server.rs":{"mutants":[{"id":"abc"}]}}});
        assert_eq!(targets(&specific, true).unwrap().ids, ["abc"]);
        assert!(targets(&json!({"files":[{"path":"../"}]}), false).is_err());
    }
}
