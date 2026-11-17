// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! CI-only real Codex app-server/exec driver. The assembled fixture owns gateway boot, signed
//! plugin staging, authorization and upstream recording; this driver never substitutes a catalog.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_FRAME: u64 = 1_048_576;
const TIMEOUT: Duration = Duration::from_secs(120);
const FIXTURE_KEY_ENV: &str = "BUSBAR_CODEX_FIXTURE_KEY";

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::result::Result<Vec<u8>, String>>,
    stderr: PathBuf,
    key: String,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Ok(bytes) = fs::read(&self.stderr) {
            let clean = String::from_utf8_lossy(&bytes).replace(&self.key, "<fixture-credential>");
            let _ = fs::write(&self.stderr, clean);
        }
    }
}

impl Client {
    fn spawn(
        binary: &Path,
        home: &Path,
        workspace: &Path,
        key: &str,
        mode: &[&str],
        stderr: PathBuf,
    ) -> Result<Self> {
        let log = fs::File::create(&stderr)?;
        let mut command = Command::new(binary);
        command
            .args(mode)
            .current_dir(workspace)
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").ok_or("CI PATH is missing")?,
            )
            .env("HOME", home)
            .env("CODEX_HOME", home)
            .env("TMPDIR", workspace.join("tmp"))
            .env(FIXTURE_KEY_ENV, key)
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log);
        let mut child = command.spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or("Codex stdout is missing")?;
        let (send, lines) = mpsc::sync_channel(8);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                let read = (&mut reader)
                    .take(MAX_FRAME + 1)
                    .read_until(b'\n', &mut line);
                let done = match read {
                    Ok(0) => break,
                    Ok(_) if line.len() as u64 > MAX_FRAME => {
                        Err("Codex output frame exceeds 1 MiB".to_owned())
                    }
                    Ok(_) => Ok(line),
                    Err(_) => Err("Codex stdout could not be read".to_owned()),
                };
                let failed = done.is_err();
                if send.send(done).is_err() || failed {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            lines,
            stderr,
            key: key.to_owned(),
        })
    }

    fn send(&mut self, request: Value) -> Result<()> {
        let stdin = self.stdin.as_mut().ok_or("Codex stdin is closed")?;
        serde_json::to_writer(&mut *stdin, &request)?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;
        Ok(())
    }

    fn response(&mut self, id: u32) -> Result<Value> {
        let deadline = Instant::now() + TIMEOUT;
        for _ in 0..4096 {
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or("Codex response timeout")?;
            let line = self
                .lines
                .recv_timeout(left)
                .map_err(|_| "Codex closed or timed out before its response")?
                .map_err(|_| "Codex stdout failed or exceeded its bound")?;
            let value: Value = serde_json::from_slice(&line)?;
            if value.get("id") == Some(&json!(id)) {
                if value.get("error").is_some() {
                    return Err("Codex rejected the app-server request".into());
                }
                return value
                    .get("result")
                    .cloned()
                    .ok_or_else(|| "Codex response lacks result".into());
            }
        }
        Err("Codex response exceeded the notification bound".into())
    }

    fn finished_exec(&mut self) -> Result<Vec<Value>> {
        self.stdin.take();
        let deadline = Instant::now() + TIMEOUT;
        let mut events = Vec::new();
        let mut bytes = 0usize;
        loop {
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or("Codex exec timeout")?;
            match self.lines.recv_timeout(left) {
                Ok(Ok(line)) => {
                    bytes += line.len();
                    if events.len() >= 4096 || bytes > 8 * 1_048_576 {
                        return Err("Codex exec exceeded the event bound".into());
                    }
                    let sanitized =
                        String::from_utf8(line)?.replace(&self.key, "<fixture-credential>");
                    events.push(serde_json::from_str(&sanitized)?);
                }
                Ok(Err(_)) => return Err("Codex exec output exceeded its bound or failed".into()),
                Err(mpsc::RecvTimeoutError::Timeout) => return Err("Codex exec timeout".into()),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        // Stdout can close before process exit. Bound that final wait too.
        loop {
            if let Some(status) = self.child.try_wait()? {
                if !status.success() {
                    return Err("Codex exec exited unsuccessfully".into());
                }
                break;
            }
            if Instant::now() >= deadline {
                return Err("Codex exec did not exit".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !events.iter().any(|event| event["type"] == "turn.completed") {
            return Err("Codex exec did not complete a turn".into());
        }
        Ok(events)
    }
}

fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("fixture requires nonempty {key}").into())
}

fn config(home: &Path, gateway: &str, model: &str) -> Result<()> {
    // JSON quoted strings are also valid TOML basic strings for these bounded fixture values.
    let quote = |value: &str| serde_json::to_string(value).expect("string encoding");
    let text = format!("model_provider = \"busbar-ci\"\nmodel = {}\napproval_policy = \"never\"\nsandbox_mode = \"workspace-write\"\nweb_search = \"disabled\"\n\n[features]\napi_key_model_discovery = true\n\n[model_providers.busbar-ci]\nname = \"Busbar CI\"\nbase_url = {}\nmodel_catalog_url = {}\nenv_key = \"{FIXTURE_KEY_ENV}\"\nwire_api = \"responses\"\n", quote(model), quote(&format!("{gateway}/v1")), quote(&format!("{gateway}/v1/models?catalog=codex")));
    fs::write(home.join("config.toml"), text)?;
    Ok(())
}

fn run() -> Result<()> {
    if std::env::var("CI").as_deref() != Ok("true") || !cfg!(target_os = "linux") {
        return Err("this qualification driver runs only on Linux CI".into());
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 3 {
        return Err(
            "usage: codex_client <verified-codex-binary> <fixture.json> <output-dir>".into(),
        );
    }
    let binary = Path::new(&args[0]).canonicalize()?;
    let input = fs::read(&args[1])?;
    if input.len() > 65536 {
        return Err("fixture input exceeds 64 KiB".into());
    }
    let fixture: Value = serde_json::from_slice(&input)?;
    let gateway = required(&fixture, "gateway")?;
    let address = gateway
        .strip_prefix("http://127.0.0.1:")
        .ok_or("fixture gateway must be loopback HTTP")?;
    let port: u16 = address.parse()?;
    if port == 0 {
        return Err("fixture gateway requires a bound port".into());
    }
    let key = fs::read_to_string(required(&fixture, "credential_file")?)?;
    let key = key.trim();
    if key.is_empty() || key.len() > 8192 || key.chars().any(char::is_control) {
        return Err("fixture credential is malformed".into());
    }
    let expected = fixture["models"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or("fixture models must be a nonempty ordered list")?;
    for row in expected {
        required(row, "slug")?;
        required(row, "display_name")?;
    }
    let output = Path::new(&args[2]);
    fs::create_dir(output)?; // Refuse reuse: client state never leaks from a previous run.
    let output = output.canonicalize()?;
    let home = output.join("home");
    let workspace = output.join("workspace");
    fs::create_dir(&home)?;
    fs::create_dir_all(workspace.join("tmp"))?;
    config(&home, gateway, required(&expected[0], "slug")?)?;
    let mut client = Client::spawn(
        &binary,
        &home,
        &workspace,
        key,
        &["app-server"],
        output.join("app-server.stderr"),
    )?;
    client.send(json!({"id":1,"method":"initialize","params":{
        "clientInfo":{"name":"busbar-catalog-ci","version":"1.0.0"},
        "capabilities":{"experimentalApi":true}
    }}))?;
    client.response(1)?;
    client.send(json!({"method":"initialized"}))?;
    client.send(
        json!({"id":2,"method":"model/list","params":{"limit":1000,"includeHidden":false}}),
    )?;
    let result = client.response(2)?;
    let rows = result["data"]
        .as_array()
        .ok_or("model/list did not return data")?;
    if rows.len() != expected.len() || !result["nextCursor"].is_null() {
        return Err(
            "model/list inventory count/pagination differs from the configured fixture".into(),
        );
    }
    for (index, (row, wanted)) in rows.iter().zip(expected).enumerate() {
        if row["model"] != wanted["slug"]
            || row["displayName"] != wanted["display_name"]
            || row["hidden"] != false
            || row["isDefault"] != (index == 0)
            || row["supportedReasoningEfforts"] != json!([])
        {
            return Err(
                format!("model/list row {index} differs from the declared baseline").into(),
            );
        }
    }
    fs::write(
        output.join("model-list.json"),
        serde_json::to_vec_pretty(&result)?,
    )?;
    drop(client);
    if fixture["coding_task"] == true {
        let model = required(&expected[0], "slug")?;
        let prompt = "Use the shell tool to create answer.txt containing exactly catalog-tool-ok followed by a newline. Read the file back, then report completion.";
        let mut exec = Client::spawn(
            &binary,
            &home,
            &workspace,
            key,
            &[
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--model",
                model,
                prompt,
            ],
            output.join("exec.stderr"),
        )?;
        let events = exec.finished_exec()?;
        if !events.iter().any(|event| {
            event["type"] == "item.completed"
                && event["item"]["type"] == "command_execution"
                && event["item"]["exit_code"] == 0
        }) {
            return Err("Codex exec did not record a successful shell tool execution".into());
        }
        if fs::read(workspace.join("answer.txt"))? != b"catalog-tool-ok\n" {
            return Err(
                "coding task did not produce the independently checked file content".into(),
            );
        }
        fs::write(
            output.join("exec-events.json"),
            serde_json::to_vec_pretty(&events)?,
        )?;
    }
    fs::write(
        output.join("client-result.json"),
        serde_json::to_vec_pretty(&json!({
            "schema":"busbar.codex-client-result/1", "model_list":"pass",
            "coding_task":if fixture["coding_task"] == true {"pass"} else {"not-requested"},
            "scope":"client-driver only; assembled host/upstream/auth evidence is separately required",
            "live_provider_qualification":false
        }))?,
    )?;
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Codex client qualification failed: {error}");
        std::process::exit(1);
    }
}
