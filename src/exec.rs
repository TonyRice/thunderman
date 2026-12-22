#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// A fully-described command. This is what the privileged helper actually runs
/// and what is written to the diagnostics log.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CmdSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub timeout_secs: u64,
    pub redact: Vec<String>,
}

impl CmdSpec {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            env: Vec::new(),
            cwd: None,
            timeout_secs: 30,
            redact: Vec::new(),
        }
    }

    pub fn timeout(mut self, seconds: u64) -> Self {
        self.timeout_secs = seconds;
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn cwd(mut self, path: impl Into<PathBuf>) -> Self {
        self.cwd = Some(path.into());
        self
    }

    pub fn redact(mut self, secret: impl Into<String>) -> Self {
        let secret = secret.into();
        if !secret.is_empty() {
            self.redact.push(secret);
        }
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CmdResult {
    pub command: String,
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub duration_ms: u128,
    pub error: Option<String>,
}

impl CmdResult {
    pub fn ok(&self) -> bool {
        self.error.is_none() && !self.timed_out && self.status == Some(0)
    }
}

thread_local! {
    static CAPTURE: RefCell<Option<Vec<CmdResult>>> = const { RefCell::new(None) };
}

/// Start capturing command results on this thread. Used by the worker for
/// user-requested status refreshes so the diagnostics tab can show the exact
/// read-only commands without flooding the log during every poll.
pub fn start_capture() {
    CAPTURE.with(|capture| {
        *capture.borrow_mut() = Some(Vec::new());
    });
}

pub fn take_capture() -> Vec<CmdResult> {
    CAPTURE.with(|capture| capture.borrow_mut().take().unwrap_or_default())
}

fn record(result: &CmdResult) {
    CAPTURE.with(|capture| {
        if let Some(results) = capture.borrow_mut().as_mut() {
            results.push(result.clone());
        }
    });
}

pub fn run_spec(spec: &CmdSpec) -> CmdResult {
    run_process(
        &spec.program,
        &spec.args,
        &spec.env,
        spec.cwd.as_deref(),
        None,
        Duration::from_secs(spec.timeout_secs.max(1)),
        &spec.redact,
    )
}

/// Runs a process with a hard timeout, capturing stdout and stderr.
/// The command is always returned in a loggable, redacted form.
pub fn run_process(
    program: &str,
    args: &[String],
    env: &[(String, String)],
    cwd: Option<&Path>,
    stdin_data: Option<&str>,
    timeout: Duration,
    redact: &[String],
) -> CmdResult {
    let mut display = command_line(program, args);
    for secret in redact {
        if !secret.is_empty() {
            display = display.replace(secret, "<redacted>");
        }
    }

    let started = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(cwd.unwrap_or_else(|| Path::new(".")))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let result = CmdResult {
                command: display,
                status: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                duration_ms: started.elapsed().as_millis(),
                error: Some(err.to_string()),
            };
            record(&result);
            return result;
        }
    };

    if let Some(data) = stdin_data {
        if let Some(mut stdin) = child.stdin.take() {
            let owned = data.to_owned();
            // Most payloads here are small, but write in a thread so a slow
            // polkit prompt can never fill our pipe buffer.
            thread::spawn(move || {
                let _ = stdin.write_all(owned.as_bytes());
            });
        }
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_thread = stdout_pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    });
    let err_thread = stderr_pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    });

    let mut timed_out = false;
    let mut status = None;
    loop {
        match child.try_wait() {
            Ok(Some(exit)) => {
                status = exit.code();
                break;
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    let _ = child.kill();
                    if let Ok(exit) = child.wait() {
                        status = exit.code();
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let stdout = out_thread
                    .and_then(|t| t.join().ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                let stderr = err_thread
                    .and_then(|t| t.join().ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                let result = CmdResult {
                    command: display,
                    status: None,
                    stdout,
                    stderr,
                    timed_out,
                    duration_ms: started.elapsed().as_millis(),
                    error: Some(err.to_string()),
                };
                record(&result);
                return result;
            }
        }
    }

    let stdout = out_thread
        .and_then(|t| t.join().ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let stderr = err_thread
        .and_then(|t| t.join().ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();

    let result = CmdResult {
        command: display,
        status,
        stdout,
        stderr,
        timed_out,
        duration_ms: started.elapsed().as_millis(),
        error: None,
    };
    record(&result);
    result
}

pub fn command_line(program: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_shell(program));
    for arg in args {
        parts.push(quote_shell(arg));
    }
    parts.join(" ")
}

fn quote_shell(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    let safe = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,".contains(c));
    if safe {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

pub fn result_output(result: &CmdResult) -> String {
    let mut parts = Vec::new();
    if !result.stdout.trim().is_empty() {
        parts.push(result.stdout.trim_end().to_owned());
    }
    if !result.stderr.trim().is_empty() {
        parts.push(format!("stderr: {}", result.stderr.trim_end()));
    }
    if let Some(error) = &result.error {
        if result.stderr.trim().is_empty() {
            parts.push(format!("error: {error}"));
        }
    }
    if result.timed_out {
        parts.push("timed out".to_owned());
    }
    parts.join("\n")
}
