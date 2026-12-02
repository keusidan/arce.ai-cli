//! Practical integration tests for ARCE: Japanese Markdown streaming, 429 fallback,
//! auto-continue on length, secret redaction, and undo/file restoration.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One scripted answer: an HTTP status and the SSE chunks (`data:` payloads).
#[derive(Clone)]
struct Reply {
    status: u16,
    chunks: Vec<Value>,
}

fn sse(chunks: Vec<Value>) -> Reply {
    Reply { status: 200, chunks }
}

fn text_reply(t: &str) -> Reply {
    sse(vec![
        json!({"choices":[{"delta":{"content": t}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":3}}),
    ])
}

fn tool_reply(name: &str, args: Value) -> Reply {
    sse(vec![
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":name,"arguments":""}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":args.to_string()}}]}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
    ])
}

struct Server {
    url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

/// Serves [replies] in order (the last one again when they run out).
async fn serve(replies: Vec<Reply>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let bodies = Arc::new(Mutex::new(vec![]));
    let seen = bodies.clone();
    tokio::spawn(async move {
        let mut n = 0usize;
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let reply = replies[n.min(replies.len() - 1)].clone();
            n += 1;
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = vec![];
                let mut tmp = [0u8; 8192];
                let body_start;
                loop {
                    let k = sock.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..k]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        body_start = p + 4;
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..body_start]).to_lowercase();
                let len: usize =
                    head.lines().find_map(|l| l.strip_prefix("content-length:")).map(|v| v.trim().parse().unwrap()).unwrap_or(0);
                while buf.len() < body_start + len {
                    let k = sock.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..k]);
                }
                let body: Value = serde_json::from_slice(&buf[body_start..body_start + len]).unwrap_or(Value::Null);
                seen.lock().unwrap().push(body);
                let mut out = if reply.status == 200 {
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n".to_string()
                } else {
                    format!(
                        "HTTP/1.1 {} Error\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{{\"error\":{{\"message\":\"rate limited\"}}}}",
                        reply.status
                    )
                };
                if reply.status == 200 {
                    for c in &reply.chunks {
                        out.push_str(&format!("data: {c}\n\n"));
                    }
                    out.push_str("data: [DONE]\n\n");
                }
                let _ = sock.write_all(out.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Server { url, bodies }
}

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new(settings: &str) -> Home {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("home/config")).unwrap();
        std::fs::create_dir_all(dir.path().join("work")).unwrap();
        std::fs::write(dir.path().join("home/config/settings.toml"), settings).unwrap();
        Home { dir }
    }
    fn work(&self) -> std::path::PathBuf {
        self.dir.path().join("work")
    }
    async fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_arce"))
            .args(args)
            .current_dir(self.work())
            .env("ARCE_HOME", self.dir.path().join("home"))
            .env("NO_COLOR", "1")
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

fn settings_for(url: &str, extra: &str) -> String {
    format!(
        "model = \"fake|m1\"\n{extra}\n[[providers]]\nid = \"fake\"\nbase_url = \"{url}\"\n[[providers.models]]\nid = \"m1\"\ncontext_tokens = 100000\n"
    )
}

// ---------------------------------------------------------------------------
// 1. Streaming Japanese Markdown with wide-character table & code block
// ---------------------------------------------------------------------------

fn japanese_markdown_reply() -> Reply {
    let table_and_code = concat!(
        "# 日本語レポート\n\n",
        "| 名前 | 説明 | 状態 |\n",
        "|------|------|------|\n",
        "| 東京 | 首都 | 完了 |\n",
        "| 大阪 | 関西 | 進行中 |\n\n",
        "```rust\n",
        "fn main() {\n",
        "    println!(\"こんにちは世界\");\n",
        "}\n",
        "```\n",
    );
    let mid = table_and_code.len() / 2;
    let mut split_at = mid;
    while !table_and_code.is_char_boundary(split_at) {
        split_at -= 1;
    }
    let (a, b) = table_and_code.split_at(split_at);
    sse(vec![
        json!({"choices":[{"delta":{"content": a}}]}),
        json!({"choices":[{"delta":{"content": b}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":20}}),
    ])
}

#[tokio::test(flavor = "multi_thread")]
async fn streaming_japanese_markdown_text_mode() {
    let server = serve(vec![japanese_markdown_reply()]).await;
    let home = Home::new(&settings_for(&server.url, ""));
    let (code, stdout, stderr) = home.run(&["-p", "表を作って", "--output-format", "text"]).await;
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stdout.contains("日本語レポート"), "missing heading: {stdout}");
    assert!(stdout.contains("東京"), "missing wide-char table content: {stdout}");
    assert!(stdout.contains("大阪"), "missing wide-char table content: {stdout}");
    assert!(stdout.contains("```rust"), "missing code block: {stdout}");
    assert!(stdout.contains("こんにちは世界"), "missing Japanese in code: {stdout}");
    assert!(stdout.contains("| 名前 | 説明 | 状態 |"), "missing table header: {stdout}");
}

#[tokio::test(flavor = "multi_thread")]
async fn streaming_japanese_markdown_json_mode() {
    let server = serve(vec![japanese_markdown_reply()]).await;
    let home = Home::new(&settings_for(&server.url, ""));
    let (code, stdout, stderr) = home.run(&["-p", "表を作って", "--output-format", "json"]).await;
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    let result: Value = serde_json::from_str(stdout.lines().last().unwrap_or("{}")).unwrap();
    assert_eq!(result["status"], "done", "unexpected result: {result}");
    let text = result["result"].as_str().unwrap_or("");
    assert!(text.contains("日本語レポート"), "missing heading: {text}");
    assert!(text.contains("東京"), "missing wide char: {text}");
    assert!(text.contains("```rust"), "missing code block: {text}");
    assert!(text.contains("こんにちは世界"), "missing code content: {text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn streaming_japanese_markdown_stream_json_mode() {
    let server = serve(vec![japanese_markdown_reply()]).await;
    let home = Home::new(&settings_for(&server.url, ""));
    let (code, stdout, stderr) = home.run(&["-p", "表を作って", "--output-format", "stream-json"]).await;
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(!lines.is_empty(), "no stream-json output");
    let events: Vec<Value> = lines.iter().map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad json line {l:?}: {e}"))).collect();
    let has_text = events.iter().any(|e| e["type"] == "text" && e["text"].as_str().unwrap_or("").contains("東京"));
    assert!(has_text, "no text event containing table content: {events:?}");
    let has_code = events.iter().any(|e| e["type"] == "text" && e["text"].as_str().unwrap_or("").contains("こんにちは世界"));
    assert!(has_code, "no text event containing code block: {events:?}");
    let end = events.iter().find(|e| e["type"] == "reply_end");
    assert!(end.is_some(), "missing reply_end: {events:?}");
    assert_eq!(end.unwrap()["ok"], true);
}

// ---------------------------------------------------------------------------
// 2. 429 fallback before first output vs error after partial output
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn rate_limited_fallback_before_first_output() {
    let bad = serve(vec![Reply { status: 429, chunks: vec![] }]).await;
    let good = serve(vec![text_reply("代わりに答えます。")]).await;
    let settings = format!(
        "model = \"a|m\"\n[[fallback]]\nfrom = \"a|*\"\ntargets = [\"b|m\"]\n[[providers]]\nid = \"a\"\nbase_url = \"{}\"\n[[providers]]\nid = \"b\"\nbase_url = \"{}\"\n",
        bad.url, good.url
    );
    let home = Home::new(&settings);
    let (code, stdout, stderr) = home.run(&["-p", "hi"]).await;
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("代わりに答えます。"), "stdout: {stdout}");
    assert_eq!(bad.bodies.lock().unwrap().len(), 1);
    assert_eq!(good.bodies.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn error_after_partial_output_does_not_fallback() {
    // First server: sends partial content, then a malformed SSE event to force a stream error.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bad_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let bad_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let bad_bodies2 = bad_bodies.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            let bad_bodies2 = bad_bodies2.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf);
                let len = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let body_start = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                while buf.len() < body_start + len {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body: Value = serde_json::from_slice(&buf[body_start..body_start + len]).unwrap_or(json!({}));
                bad_bodies2.lock().unwrap().push(body);
                // Send partial content then a provider error event to force a stream error after output.
                let resp = concat!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"途中まで\"}}]}\n\n",
                    "data: {\"error\":{\"message\":\"mid-stream failure\"}}\n\n",
                    "data: [DONE]\n\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let good = serve(vec![text_reply("フォールバック先")]).await;
    let settings = format!(
        "model = \"a|m\"\n[[fallback]]\nfrom = \"a|*\"\ntargets = [\"b|m\"]\n[[providers]]\nid = \"a\"\nbase_url = \"{}\"\n[[providers]]\nid = \"b\"\nbase_url = \"{}\"\n",
        bad_url, good.url
    );
    let home = Home::new(&settings);
    let (code, _stdout, _stderr) = home.run(&["-p", "hi"]).await;
    assert_ne!(code, 0, "should fail after partial output; fallback must not happen");
    assert!(good.bodies.lock().unwrap().is_empty(), "fallback should not have been used after partial output");
}
// ---------------------------------------------------------------------------
// 3. Auto-continue on finish_reason == length
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn auto_continue_on_length_until_stop() {
    // First reply is cut off by length; second completes with stop.
    let server = serve(vec![
        sse(vec![
            json!({"choices":[{"delta":{"content":"前半部分。"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}),
        ]),
        sse(vec![
            json!({"choices":[{"delta":{"content":"後半部分。"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":5}}),
        ]),
    ])
    .await;
    let home = Home::new(&settings_for(&server.url, ""));
    let (code, stdout, stderr) = home.run(&["-p", "続きを全部出して", "--output-format", "text"]).await;
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stdout.contains("前半部分。"), "missing first part: {stdout}");
    assert!(stdout.contains("後半部分。"), "missing continued part: {stdout}");
    // Two requests: the initial one and the auto-continuation.
    assert_eq!(server.bodies.lock().unwrap().len(), 2, "expected initial + continuation request");
    // The continuation request should include the assistant partial and the continue prompt.
    let bodies = server.bodies.lock().unwrap();
    let second = &bodies[1];
    let msgs = second["messages"].as_array().unwrap();
    let has_continue = msgs.iter().any(|m| m["role"] == "user" && m["content"].as_str().unwrap_or("").to_lowercase().contains("continue"));
    assert!(has_continue, "continuation request missing Continue prompt: {second}");
    let has_partial = msgs.iter().any(|m| m["role"] == "assistant" && m["content"].as_str().unwrap_or("").contains("前半部分。"));
    assert!(has_partial, "continuation request missing assistant partial: {second}");
}
// ---------------------------------------------------------------------------
// 4. Secret redaction in tool output
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn secret_redaction_in_tool_output() {
    // The model reads a file containing a secret; the tool result sent back to the model
    // and the visible output must have the secret redacted.
    let dir = tempfile::tempdir().unwrap();
    let home_dir = dir.path().join("home");
    let work_dir = dir.path().join("work");
    std::fs::create_dir_all(home_dir.join("config")).unwrap();
    std::fs::create_dir_all(home_dir.join("data")).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    // Secret store with a known value.
    std::fs::write(home_dir.join("data/secrets.json"), r#"{"MY_SECRET":{"value":"super-secret-token-12345","hosts":[]}}"#).unwrap();
    // A file in the work dir containing the secret.
    std::fs::write(work_dir.join("leak.txt"), "token=super-secret-token-12345\n").unwrap();

    let server = serve(vec![tool_reply("read_file", json!({"path": "leak.txt"})), text_reply("done")]).await;
    std::fs::write(home_dir.join("config/settings.toml"), settings_for(&server.url, "")).unwrap();

    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_arce"))
        .args(["-p", "read leak.txt", "--mode", "auto-edit", "--output-format", "json"])
        .current_dir(&work_dir)
        .env("ARCE_HOME", &home_dir)
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    // The raw secret must not appear in stdout/stderr.
    assert!(!stdout.contains("super-secret-token-12345"), "secret leaked in stdout: {stdout}");
    assert!(!stderr.contains("super-secret-token-12345"), "secret leaked in stderr: {stderr}");
    // The tool result sent back to the model (second request) must be redacted.
    let bodies = server.bodies.lock().unwrap();
    assert!(bodies.len() >= 2, "expected at least 2 requests, got {}", bodies.len());
    let second = bodies[1]["messages"].as_array().unwrap();
    let tool_msg = second
        .iter()
        .find(|m| m["role"] == "tool" || (m["role"] == "user" && m["content"].as_str().unwrap_or("").contains("read_file")))
        .unwrap();
    let tool_content = tool_msg["content"].as_str().unwrap_or("").to_string();
    assert!(!tool_content.contains("super-secret-token-12345"), "secret leaked in tool message: {tool_content}");
    assert!(
        tool_content.contains("[REDACTED") || tool_content.contains("REDACTED") || tool_content.contains("[secret:"),
        "expected redaction marker in: {tool_content}"
    );
}
// ---------------------------------------------------------------------------
// 5. /undo or file restoration test
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn undo_restores_changed_file() {
    // Interactive-ish sequence through -p is tricky for /undo; instead use a session
    // that exercises undo through the CLI flow. We run one turn that writes a file,
    // then invoke the binary in a way that triggers /undo. The easiest reliable way:
    // use a REPL-style script via stdin with --output-format json is not directly supported,
    // so we test undo through a two-step process: first run creates file, second run
    // resumes and issues /undo via prompt?
    //
    // Alternative: run interactive-like by piping "/undo\n/quit\n" to stdin.
    // ARCE reads from stdin in REPL mode; in -p mode it reads stdin as the prompt.
    // We use `-p` for the first step, then pipe /undo into a second invocation.
    let dir = tempfile::tempdir().unwrap();
    let home_dir = dir.path().join("home");
    let work_dir = dir.path().join("work");
    std::fs::create_dir_all(home_dir.join("config")).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::write(work_dir.join("target.txt"), "original").unwrap();

    // First turn: model writes to target.txt
    let server = serve(vec![
        tool_reply("write_file", json!({"path": "target.txt", "content": "modified"})),
        text_reply("wrote it"),
        // Second invocation will resume the session and we send /undo as a prompt.
        text_reply("undone"),
    ])
    .await;
    std::fs::write(home_dir.join("config/settings.toml"), settings_for(&server.url, "")).unwrap();

    // Step 1: modify the file via the agent.
    let out1 = tokio::process::Command::new(env!("CARGO_BIN_EXE_arce"))
        .args(["-p", "change target.txt", "--mode", "auto-edit", "--output-format", "text"])
        .current_dir(&work_dir)
        .env("ARCE_HOME", &home_dir)
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    let code1 = out1.status.code().unwrap_or(-1);
    let stderr1 = String::from_utf8_lossy(&out1.stderr).to_string();
    assert_eq!(code1, 0, "step 1 failed: {stderr1}");
    let after_write = std::fs::read_to_string(work_dir.join("target.txt")).unwrap();
    assert_eq!(after_write, "modified", "file should be modified after step 1");

    // Step 2: resume and ask for undo via /undo command in -p mode.
    // -p takes the prompt text; /undo is a slash command the controller handles.
    let out2 = tokio::process::Command::new(env!("CARGO_BIN_EXE_arce"))
        .args(["-p", "/undo", "--mode", "auto-edit", "--output-format", "text", "--continue"])
        .current_dir(&work_dir)
        .env("ARCE_HOME", &home_dir)
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    let code2 = out2.status.code().unwrap_or(-1);
    let stdout2 = String::from_utf8_lossy(&out2.stdout).to_string();
    let stderr2 = String::from_utf8_lossy(&out2.stderr).to_string();
    assert_eq!(code2, 0, "step 2 failed: stderr={stderr2}\nstdout={stdout2}");
    let restored = std::fs::read_to_string(work_dir.join("target.txt")).unwrap();
    assert_eq!(restored, "original", "file should be restored after /undo, got: {restored}");
}
