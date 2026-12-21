//! Mutation Server Protocol 0.4. Keep diagnostics and Ruby subprocess output
//! separate from the Content-Length framed JSON-RPC channel.
use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{net::IpAddr, path::Path, process::Stdio};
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
                        match execute(run, targets, options, config.as_deref(), &mut out).await {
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

async fn execute(
    run: bool,
    selection: Selection,
    options: &[String],
    config: Option<&str>,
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
