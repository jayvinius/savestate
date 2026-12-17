//! One-shot JSON envelope and a fixed, named stdio MCP tool set. No shell or
//! caller-specified executable, working directory, credentials or raw argv.
use super::*;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

fn failure(message: &str) -> Value {
    let (code, recovery) = if message.contains("integration conflict: ") {
        ("INTEGRATION_CONFLICT", "resolve_inputs")
    } else if message.contains("permission denied")
        || message.contains("required user")
        || message.contains("admin required")
        || message.contains("owner required")
        || message.contains("assigned reviewer")
        || message.contains("agent cannot")
    {
        ("FORBIDDEN", "check_role")
    } else if message.contains("credential expired") || message.contains("unknown user") {
        ("AUTH_REQUIRED", "check_credentials")
    } else if message.contains("idempotency key reused") {
        ("KEY_REUSED", "inspect_receipt")
    } else if message.contains("stale task version") || message.contains("task ID already used") {
        ("TASK_CHANGED", "refresh_tasks")
    } else if message.contains("expired") {
        ("EXPIRED", "refresh_tasks")
    } else if message.contains("changed")
        || message.contains("stale")
        || message.contains("obsolete")
    {
        ("STALE_REVISION", "refresh_preview")
    } else if message.contains("approval required") {
        ("APPROVAL_REQUIRED", "request_human_review")
    } else if message.contains("dirty") {
        ("DIRTY_WORKSPACE", "inspect_status")
    } else if message.contains("lock required") {
        ("LOCK_REQUIRED", "inspect_locks")
    } else if message.contains("quorum") {
        ("UNAVAILABLE", "reconcile_before_retry")
    } else {
        ("COMMAND_FAILED", "inspect_error")
    };
    let details = message
        .split_once("integration conflict: ")
        .and_then(|(_, raw)| serde_json::from_str::<Value>(raw).ok());
    json!({"schema":1,"ok":false,"error":{"code":code,"message":message,"recovery":recovery,"details":details}})
}
fn run(args: &[String]) -> Result<Value> {
    let mut a = args.to_vec();
    let cmd = a.first().context("missing command")?.clone();
    ensure!(
        !matches!(
            cmd.as_str(),
            "mcp" | "--json" | "-C" | "agent" | "watch" | "stack"
        ) && !(cmd == "record" && a.get(1).is_some_and(|v| v == "--stdin")),
        "use a one-shot command"
    );
    if (matches!(cmd.as_str(), "status" | "inbox" | "locks") && a.len() == 1)
        || (cmd == "review" && a.len() == 3 && a[1] == "--stack")
        || (cmd == "admin" && a.len() == 2 && a[1] == "status")
    {
        a.push("--json".into());
    }
    let output = std::process::Command::new(env::current_exe()?)
        .args(&a)
        .output()?;
    if !output.status.success() {
        return Ok(failure(
            String::from_utf8_lossy(&output.stderr)
                .trim()
                .trim_start_matches("Error: "),
        ));
    }
    let text = String::from_utf8(output.stdout)?;
    let data = match cmd.as_str() {
        "task" | "conflicts" | "context" | "impact" | "integration" | "layers" | "pending"
        | "record-preview" | "status" => serde_json::from_str(&text)?,
        "record" => json!({"change":text.trim()}),
        "show" if a.len() == 3 && a[1] == "--stack" && a[2] == "--version" => {
            let (version, patch) = text.split_once('\n').context("missing stack version")?;
            json!({"version":version,"patch":patch})
        }
        "inbox" | "locks" | "admin" | "review" if a.last().is_some_and(|v| v == "--json") => {
            serde_json::from_str(&text).unwrap_or_else(|_| json!({"text":text}))
        }
        _ => json!({"text":text}),
    };
    Ok(json!({"schema":1,"ok":true,"data":data}))
}
pub fn envelope(args: &[String]) -> Result<()> {
    let result = run(args).unwrap_or_else(|e| failure(&e.to_string()));
    println!("{result}");
    if result["ok"] != true {
        std::process::exit(1)
    }
    Ok(())
}

// Placeholders are single literal argv entries. Only the final file list expands.
const READ: &[(&str, &str, &str)] = &[
    ("status", "Working changes", "status"),
    ("layers", "Saved local stack", "layers"),
    (
        "preview",
        "Inspect selected files before recording",
        "record-preview -- $files",
    ),
    (
        "stack",
        "Inspect saved changes and publication version",
        "show --stack --version",
    ),
    (
        "tasks",
        "Current tasks, review requests and file overlaps",
        "task list",
    ),
    (
        "context",
        "Local stack history and Godot dependencies, budget in bytes",
        "context $path --budget $budget",
    ),
    (
        "impact",
        "Direct resource references in saved files",
        "impact $path --budget $budget",
    ),
    (
        "task",
        "Read a task by ID including expired or closed tasks",
        "task get $id",
    ),
    ("inbox", "Open reviews", "inbox"),
    (
        "review",
        "Read a submitted stack and remember its digest locally",
        "review --stack $tip",
    ),
    (
        "check",
        "Check integration of submitted tasks without checkout",
        "integration check $tasks",
    ),
];
const WRITE: &[(&str, &str, &str)] = &[
    (
        "start",
        "Declare advisory file intents, ttl in seconds",
        "task start $id $ttl $title -- $files",
    ),
    (
        "update",
        "Replace intents and renew a lease",
        "task update $id $version $ttl -- $files",
    ),
    (
        "attach",
        "Associate the saved submitted tip and check integration",
        "task attach $id $version",
    ),
    ("close", "Release a task", "task close $id $version"),
    (
        "record",
        "Record exactly a previewed selection once",
        "record --once $key --expect $digest $message -- $files",
    ),
    (
        "submit",
        "Publish the exact saved stack for review",
        "submit --stack --expect $version",
    ),
    (
        "request",
        "Assign the saved submitted tip to a reviewer",
        "task request $id $version $reviewer",
    ),
    (
        "verdict",
        "Give advisory feedback on an assigned stack",
        "task verdict $id $version $digest $decision $note",
    ),
];
fn spec(name: &str, description: &str, template: &str) -> Value {
    let mut props = json!({});
    let mut required = vec![];
    for key in template
        .split_whitespace()
        .filter_map(|w| w.strip_prefix('$'))
    {
        required.push(key);
        props[key] = match key {
            "tasks" => {
                json!({"type":"array","minItems":2,"maxItems":16,"uniqueItems":true,"items":{"type":"string","minLength":1}})
            }
            "files" => {
                json!({"type":"array","minItems":1,"maxItems":256,"items":{"type":"string","minLength":1}})
            }
            "ttl" => json!({"type":"integer","minimum":1,"maximum":86400}),
            "budget" => json!({"type":"integer","minimum":256,"maximum":1048576}),
            "decision" => json!({"type":"string","enum":["pass","changes"]}),
            _ => json!({"type":"string","minLength":1}),
        }
    }
    json!({"name":name,"description":description,"inputSchema":{"type":"object","required":required,"properties":props,"additionalProperties":false}})
}
fn expand(template: &str, input: &Value) -> Result<Vec<String>> {
    let mut out = vec![];
    let mut used = 0;
    for word in template.split_whitespace() {
        let Some(k) = word.strip_prefix('$') else {
            out.push(word.to_owned());
            continue;
        };
        used += 1;
        let string = |v: &Value| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .context("expected nonempty string")
        };
        match k {
            "files" | "tasks" => {
                let list = input[k].as_array().context("expected array")?;
                ensure!((1..=256).contains(&list.len()), "invalid list length");
                for v in list {
                    out.push(string(v)?);
                }
            }
            "ttl" | "budget" => out.push(
                input[k]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .context("expected positive integer")?
                    .to_string(),
            ),
            _ => out.push(string(&input[k])?),
        }
    }
    ensure!(
        input.as_object().is_some_and(|o| o.len() == used),
        "unexpected arguments"
    );
    Ok(out)
}
pub fn serve(flags: &[String]) -> Result<()> {
    let write = flags.len() == 1 && flags[0] == "--write";
    ensure!(write || flags.is_empty(), "mcp [--write]");
    if env::var_os("STACK_KEY").is_some() {
        let user =
            env::var("STACK_USER").context("set STACK_USER to a dedicated agent identity")?;
        ensure!(
            !matches!(user.as_str(), "" | "admin" | "ci"),
            "use a dedicated agent identity for MCP"
        );
    }
    let tools = READ
        .iter()
        .chain(if write { WRITE } else { &[] })
        .collect::<Vec<_>>();
    let mut initialized = false;
    let mut ready = false;
    let mut stdin = std::io::stdin().lock();
    loop {
        let mut bytes = vec![];
        use std::io::Read;
        let n = stdin.by_ref().take(1 << 20).read_until(b'\n', &mut bytes)?;
        if n == 0 {
            break;
        }
        ensure!(n < 1 << 20, "MCP request too large");
        let parsed = serde_json::from_slice::<Value>(&bytes);
        let malformed = parsed.is_err();
        let req = parsed.unwrap_or(Value::Null);
        let id = &req["id"];
        let method = req["method"].as_str().unwrap_or("");
        let params = &req["params"];
        let err = |code: i32, message: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}});
        let ok = |result: Value| json!({"jsonrpc":"2.0","id":id,"result":result});
        let response = if malformed {
            err(-32700, "Parse error")
        } else if req["jsonrpc"] != "2.0" || method.is_empty() {
            err(-32600, "Invalid Request")
        } else if req.get("id").is_none() {
            if initialized && method == "notifications/initialized" {
                ready = true
            }
            continue;
        } else if !(id.is_string() || id.is_i64() || id.is_u64()) {
            err(-32600, "Invalid request ID")
        } else {
            match method {
                "initialize" if !initialized => {
                    initialized = true;
                    ok(
                        json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"stacksave","version":env!("CARGO_PKG_VERSION")}}),
                    )
                }
                "ping" => ok(json!({})),
                _ if !ready => err(-32002, "Initialize first"),
                "tools/list" => {
                    ok(json!({"tools":tools.iter().map(|(n,d,t)|spec(n,d,t)).collect::<Vec<_>>()}))
                }
                "tools/call" => {
                    if let Some((_, _, template)) =
                        tools.iter().find(|(n, _, _)| params["name"] == *n)
                    {
                        let empty = json!({});
                        match expand(template, params.get("arguments").unwrap_or(&empty)) {
                            Err(e) => err(-32602, &e.to_string()),
                            Ok(args) => {
                                let data = run(&args).unwrap_or_else(|e| failure(&e.to_string()));
                                ok(
                                    json!({"content":[{"type":"text","text":data.to_string()}],"isError":data["ok"]!=true}),
                                )
                            }
                        }
                    } else {
                        err(-32602, "Unknown or disabled tool")
                    }
                }
                _ => err(-32601, "Method not found"),
            }
        };
        println!("{response}");
        std::io::stdout().flush()?;
    }
    Ok(())
}
