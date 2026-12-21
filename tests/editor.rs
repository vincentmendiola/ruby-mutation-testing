use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{fs, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Command,
    time::timeout,
};

async fn send(out: &mut (impl AsyncWrite + Unpin), method: &str, params: Value) -> Result<()> {
    let body = json!({"jsonrpc":"2.0","id":"réponse","method":method,"params":params}).to_string();
    out.write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes())
        .await?;
    Ok(())
}
async fn receive(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    timeout(Duration::from_secs(30), async {
        let mut line = String::new();
        input.read_line(&mut line).await?;
        let len = line
            .strip_prefix("Content-Length: ")
            .context("unexpected stdout")?
            .trim()
            .parse::<usize>()?;
        line.clear();
        input.read_line(&mut line).await?;
        assert_eq!(line, "\r\n");
        let mut bytes = vec![0; len];
        input.read_exact(&mut bytes).await?;
        let response: Value = serde_json::from_slice(&bytes)?;

        Ok(response)
    })
    .await?
}

#[tokio::test]
async fn editor_discovers_one_range_then_runs_only_the_selected_mutant() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    fs::create_dir(path.join("lib"))?;
    fs::create_dir(path.join("test"))?;
    fs::write(
        path.join("lib/age.rb"),
        "def age(ok,a)\n  ok && a >= 18\nend\n",
    )?;
    fs::write(
        path.join("test/age_test.rb"),
        "require 'minitest/autorun'\nrequire 'age'\nclass AgeTest < Minitest::Test\n def test_age = assert(age(true,18))\nend\n",
    )?;
    let ruby = Command::new("ruby")
        .args(["-e", "print File.dirname(RbConfig.ruby)"])
        .output()
        .await?;
    assert!(ruby.status.success());
    let mut child = Command::new(env!("CARGO_BIN_EXE_ruby-mutation-testing"))
        .args([
            "serve",
            "stdio",
            "--",
            "--incremental",
            "--in-place",
            "--timeout-ms",
            "30000",
            "--coverage",
            "off",
            "--threshold",
            "100",
        ])
        .env(
            "PATH",
            format!(
                "{}:{}",
                String::from_utf8(ruby.stdout)?,
                std::env::var("PATH")?
            ),
        )
        .env_remove("RMT_EDITOR_IDS")
        .env_remove("RMT_LIB")
        .env_remove("BUNDLE_GEMFILE")
        .env_remove("RUBYOPT")
        .current_dir(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = BufReader::new(child.stdout.take().unwrap());
    let mut out = child.stdin.take().unwrap();
    send(&mut out, "configure", json!({})).await?;
    assert_eq!(receive(&mut input).await?["result"]["version"], "0.4.0");
    send(&mut out,"discover",json!({"files":[{"path":"lib/age.rb","range":{"start":{"line":2,"column":11},"end":{"line":2,"column":13}}}]})).await?;
    let response = receive(&mut input).await?;
    let item = response["result"]["files"]["lib/age.rb"]["mutants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["replacement"] == ">")
        .unwrap();
    for cached in [false, true] {
        send(
            &mut out,
            "mutationTest",
            json!({"mutants":{"lib/age.rb":{"mutants":[item]}}}),
        )
        .await?;
        let event = receive(&mut input).await?;
        assert_eq!(event["method"], "reportMutationTestProgress");
        let mutant = &event["params"]["files"]["lib/age.rb"]["mutants"][0];
        assert_eq!(mutant["id"], item["id"]);
        assert_eq!(mutant["status"], "Killed");
        assert_eq!(mutant["reused"] == true, cached);
        assert_eq!(receive(&mut input).await?["result"], json!({"files":{}}));
    }
    // A runner crash writes a diagnostic report before the CLI exits 2.
    // It should still surface as an RPC failure after the progress event.
    let tests = path.join("test/age_test.rb");
    let original = fs::read_to_string(&tests)?;
    fs::write(&tests, original.replace("true,18", "true,19"))?;
    send(
        &mut out,
        "mutationTest",
        json!({"mutants":{"lib/age.rb":{"mutants":[item]}}}),
    )
    .await?;
    let event = receive(&mut input).await?;
    assert_eq!(
        event["params"]["files"]["lib/age.rb"]["mutants"][0]["status"], "Survived",
        "{event}"
    );
    // Exit 1 means a completed run below the threshold.
    assert_eq!(receive(&mut input).await?["result"], json!({"files":{}}));
    fs::write(
        &tests,
        format!("raise 'mutant runner failed' if ENV['RMT_ACTIVE']\n{original}"),
    )?;
    send(
        &mut out,
        "mutationTest",
        json!({"mutants":{"lib/age.rb":{"mutants":[item]}}}),
    )
    .await?;
    let event = receive(&mut input).await?;
    assert_eq!(
        event["params"]["files"]["lib/age.rb"]["mutants"][0]["status"], "RuntimeError",
        "{event}"
    );
    let failure = receive(&mut input).await?;
    assert_eq!(failure["error"]["code"], -32603, "{failure}");
    // Disconnect while a Ruby worker has an in-place mutation on disk.
    let source = path.join("lib/age.rb");
    let before = fs::read(&source)?;
    let pid_file = path.join("worker.pid");
    fs::write(
        &tests,
        format!(
            "if ENV['RMT_ACTIVE']; File.write('worker.pid',Process.pid); sleep 30; end\n{original}"
        ),
    )?;
    send(
        &mut out,
        "mutationTest",
        json!({"mutants":{"lib/age.rb":{"mutants":[item]}}}),
    )
    .await?;
    let pid = timeout(Duration::from_secs(10), async {
        loop {
            if let Some(pid) = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.parse::<i32>().ok())
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await?;
    assert_ne!(fs::read(&source)?, before);
    drop(out);
    assert!(
        timeout(Duration::from_secs(5), child.wait())
            .await??
            .success()
    );
    assert_eq!(fs::read(&source)?, before);
    assert!(!path.join(".ruby-mutation-recovery.json").exists());
    timeout(Duration::from_secs(2), async {
        // SAFETY: signal zero checks liveness without sending a signal.
        while unsafe { libc::kill(pid, 0) } == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn socket_reconnects_after_client_disconnect() -> Result<()> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ruby-mutation-testing"))
        .args(["serve", "socket"])
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut log = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    timeout(Duration::from_secs(5), log.read_line(&mut line)).await??;
    let address = line
        .trim()
        .strip_prefix("Mutation server listening on ")
        .context("no address")?;
    assert!(address.starts_with("127.0.0.1:"));
    for _ in 0..2 {
        let mut stream = TcpStream::connect(address).await?;
        send(&mut stream, "configure", json!({})).await?;
        assert_eq!(receive(&mut BufReader::new(stream)).await?["id"], "réponse");
    }
    child.kill().await?;
    Ok(())
}
