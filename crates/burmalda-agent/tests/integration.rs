use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use burmalda_agent::{
    agent::{Agent, ContextLimits, Invocation, ToolProvider, ToolRequest},
    gateway::LiteLlmGateway,
    http,
    mcp::McpConnector,
    store::{Store, Submission},
    worker,
};
use burmalda_contracts::{Channel, CreateRun, CreateSession, Page, Run, RunStatus, Session};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};
use uuid::Uuid;

const TOKEN: &str = "test-owner-token-at-least-32-characters";

#[tokio::test]
#[ignore = "requires a running Linux Docker Engine and a local sandbox image"]
async fn linux_shell_isolates_commands_and_cleans_up_containers() {
    let image = std::env::var("BURMALDA_TEST_SHELL_IMAGE")
        .unwrap_or_else(|_| "debian:bookworm-slim".into());
    let directory =
        TestDir(std::env::temp_dir().join(format!("burmalda-shell-test-{}", Uuid::new_v4())));
    std::fs::create_dir_all(directory.0.join("examples")).unwrap();
    std::fs::write(directory.0.join("examples/input.txt"), "snapshot").unwrap();
    std::fs::write(directory.0.join("secret.txt"), "not copied").unwrap();
    let connector = McpConnector::new(vec![])
        .unwrap()
        .with_workspace(&directory.0)
        .unwrap()
        .with_linux_shell(&image)
        .await
        .unwrap();
    let invocation = Invocation {
        session_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
    };
    let tools = connector.open(invocation).await.unwrap();
    assert!(tools.specs().iter().any(|spec| spec.name == "linux_shell"));
    let request = |command: &str, files: &[&str], timeout_seconds| ToolRequest {
        invocation,
        call_id: "sandbox-test",
        name: "linux_shell",
        arguments: json!({"command":command,"files":files,"timeout_seconds":timeout_seconds})
            .as_object()
            .unwrap()
            .clone(),
    };
    let result = tools
        .call(request(
            "set -eu; test \"$(id -u)\" -eq 65534; test ! -S /var/run/docker.sock; \
         test ! -e secret.txt; test \"$(ls /sys/class/net)\" = lo; \
         awk '$2==\"/\" && $4 ~ /^ro(,|$)/ {ok=1} END {exit !ok}' /proc/mounts; \
         grep -Eq '^CapEff:[[:space:]]+0+$' /proc/self/status; \
         grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/self/status; \
         grep -Eq '^Seccomp:[[:space:]]+2$' /proc/self/status; \
         if test -f /sys/fs/cgroup/memory.max; then \
           test \"$(cat /sys/fs/cgroup/memory.max)\" = 268435456; \
           test \"$(cat /sys/fs/cgroup/memory.swap.max)\" = 0; \
           test \"$(cat /sys/fs/cgroup/pids.max)\" = 64; \
           set -- $(cat /sys/fs/cgroup/cpu.max); test \"$1\" -eq \"$2\"; \
         fi; \
         test -z \"${BURMALDA_API_TOKEN:-}\"; cat examples/input.txt; \
         printf changed > examples/input.txt; echo sandbox-stderr >&2; exit 7",
            &["examples/input.txt"],
            20,
        ))
        .await
        .unwrap();
    assert_eq!(result["exit_code"], 7, "{result}");
    assert_eq!(result["stdout"], "snapshot", "{result}");
    assert_eq!(result["stderr"], "sandbox-stderr\n", "{result}");
    assert_eq!(
        std::fs::read_to_string(directory.0.join("examples/input.txt")).unwrap(),
        "snapshot"
    );

    let escape = tools
        .call(request("true", &["../secret.txt"], 20))
        .await
        .unwrap_err();
    assert_eq!(escape.code, "invalid_workspace_path");
    let full = tools
        .call(request("head -c 40000 /dev/zero", &[], 20))
        .await
        .unwrap();
    assert_eq!(full["exit_code"], 0, "{full}");
    assert_eq!(full["stdout_truncated"], true);
    let limit = tools
        .call(request("trap '' TERM; sleep 30 & wait", &[], 2))
        .await
        .unwrap();
    assert_eq!(limit["timed_out"], true, "{limit}");
    assert!(limit["exit_code"].is_null());
    let normal_exit = tools.call(request("exit 124", &[], 20)).await.unwrap();
    assert_eq!(normal_exit["timed_out"], false);
    assert_eq!(normal_exit["exit_code"], 124);
    let cancel = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        Ok(())
    };
    let cancelled = tools
        .call_interruptible(request("sleep 30 & wait", &[], 20), std::pin::pin!(cancel))
        .await
        .unwrap_err();
    assert_eq!(cancelled.code, "cancelled");
    let gateway = serve(Router::new().route("/v1/chat/completions", post(
        |Json(request): Json<Value>| async move {
            let last = &request["messages"].as_array().unwrap().last().unwrap();
            if last["role"] == "user" {
                assert!(request["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "linux_shell"));
                return Json(json!({"choices":[{"finish_reason":"tool_calls","message":{
                    "content":null,"tool_calls":[{"id":"shell-call","type":"function","function":{
                        "name":"linux_shell","arguments":json!({"command":"cat examples/input.txt","files":["examples/input.txt"]}).to_string()
                    }}]
                }}]}));
            }
            assert_eq!(last["tool_call_id"], "shell-call");
            let result: Value = serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
            assert_eq!(result["value"]["exit_code"], 0, "{result}");
            Json(text_completion(result["value"]["stdout"].as_str().unwrap()))
        }
    ))).await;
    let adapter = LiteLlmGateway::new(
        &format!("{}/v1", gateway.url),
        "test-key".into(),
        "test-model".into(),
        200,
    )
    .unwrap();
    let agent = Agent::new(Arc::new(adapter), ContextLimits::default());
    let result = agent
        .run(
            invocation,
            vec![],
            "Use the Linux shell to read the input.".into(),
            tools.as_ref(),
            || async { Ok(false) },
        )
        .await
        .unwrap();
    assert_eq!(result, "snapshot");
    let containers = tokio::process::Command::new("docker")
        .args([
            "container",
            "ls",
            "--all",
            "--quiet",
            "--filter",
            &format!("label=io.burmalda.run={}", invocation.run_id),
        ])
        .output()
        .await
        .unwrap();
    assert!(containers.status.success());
    assert!(
        containers.stdout.trim_ascii().is_empty(),
        "{:?}",
        containers.stdout
    );
}

struct TestDir(PathBuf);

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires a Windows Docker engine supporting Hyper-V isolation and the local PowerShell image"]
async fn windows_powershell_isolates_commands_and_cleans_up_containers() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let image = std::env::var("BURMALDA_TEST_WINDOWS_SHELL_IMAGE")
        .unwrap_or_else(|_| "mcr.microsoft.com/dotnet/sdk:10.0-windowsservercore-ltsc2025".into());
    let endpoint = std::env::var("BURMALDA_WINDOWS_DOCKER_ENDPOINT").ok();
    let directory =
        TestDir(std::env::temp_dir().join(format!("burmalda-pwsh-test-{}", Uuid::new_v4())));
    std::fs::create_dir_all(directory.0.join("examples")).unwrap();
    std::fs::write(directory.0.join("examples/input.txt"), "snapshot").unwrap();
    std::fs::write(directory.0.join("private.txt"), "not copied").unwrap();
    let connector = McpConnector::new(vec![])
        .unwrap()
        .with_workspace(&directory.0)
        .unwrap()
        .with_windows_shell(&image, endpoint.as_deref())
        .await
        .unwrap();
    let invocation = Invocation {
        session_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
    };
    let tools = connector.open(invocation).await.unwrap();
    assert!(tools.specs().iter().any(|spec| spec.name == "powershell"));
    let request = |command: &str, files: &[&str], timeout_seconds| ToolRequest {
        invocation,
        call_id: "windows-shell-test",
        name: "powershell",
        arguments: json!({"command":command,"files":files,"timeout_seconds":timeout_seconds})
            .as_object()
            .unwrap()
            .clone(),
    };
    let result = tools.call(request(
        "if (-not $IsWindows -or $PSVersionTable.PSVersion.Major -lt 7) { exit 91 }; \
         if ([Security.Principal.WindowsIdentity]::GetCurrent().Name -notmatch 'ContainerUser$') { exit 92 }; \
         if (Test-Path private.txt) { exit 93 }; if ($env:BURMALDA_API_TOKEN) { exit 94 }; \
         foreach ($adapter in [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) { \
             if ($adapter.GetIPProperties().GatewayAddresses.Count -ne 0) { exit 95 } \
         }; \
         [Console]::Write((Get-Content examples/input.txt -Raw)); [Console]::Error.Write('stderr'); \
         Set-Content examples/input.txt changed; exit 7",
        &["examples/input.txt"], 120,
    )).await.unwrap();
    assert_eq!(result["exit_code"], 7, "{result}");
    assert_eq!(result["stdout"], "snapshot", "{result}");
    assert_eq!(result["stderr"], "stderr", "{result}");
    assert_eq!(
        std::fs::read_to_string(directory.0.join("examples/input.txt")).unwrap(),
        "snapshot"
    );
    let long = tools
        .call(request("Start-Sleep -Seconds 180", &[], 10))
        .await
        .unwrap();
    assert_eq!(long["timed_out"], true, "{long}");
    let cancel = async {
        tokio::time::sleep(Duration::from_secs(8)).await;
        Ok(())
    };
    let error = tools
        .call_interruptible(
            request("Start-Sleep -Seconds 180", &[], 120),
            std::pin::pin!(cancel),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "cancelled");
    let mut docker = tokio::process::Command::new("docker");
    if let Some(endpoint) = &endpoint {
        docker
            .args(["--host", endpoint])
            .env_remove("DOCKER_CONTEXT");
    }
    let remaining = docker
        .args([
            "container",
            "ls",
            "--all",
            "--quiet",
            "--filter",
            &format!("label=io.burmalda.run={}", invocation.run_id),
        ])
        .output()
        .await
        .unwrap();
    assert!(remaining.status.success());
    assert!(
        remaining.stdout.trim_ascii().is_empty(),
        "{:?}",
        remaining.stdout
    );
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Server {
    url: String,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(router: Router) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server { url, task }
}

async fn eventually_done(client: &Client, api: &str, run: &Run) -> Run {
    wait_for_run(client, api, run, Duration::from_secs(5)).await
}

async fn wait_for_run(client: &Client, api: &str, run: &Run, timeout: Duration) -> Run {
    let url = format!("{api}/runs/{}", run.id);
    tokio::time::timeout(timeout, async {
        loop {
            let run: Run = client
                .get(&url)
                .bearer_auth(TOKEN)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            if run.status.is_terminal() {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("run reached a terminal state")
}

#[tokio::test]
async fn clients_share_queue_history_and_native_tool_results() {
    let mcp = serve(Router::new().route("/mcp", post(mcp_request).delete(mcp_disconnect))).await;
    let gateway = serve(Router::new().route("/v1/chat/completions", post(gateway_request))).await;
    let connector = McpConnector::new(
        serde_json::from_value(json!([{
            "id":"test","url":format!("{}/mcp", mcp.url),"tools":["lookup"]
        }]))
        .unwrap(),
    )
    .unwrap();
    let gateway = LiteLlmGateway::new(
        &format!("{}/v1", gateway.url),
        "proxy-key".into(),
        "alias".into(),
        200,
    )
    .unwrap();
    let agent = Agent::new(Arc::new(gateway), ContextLimits::default());
    let store = Store::open(":memory:").unwrap();
    let wake = Arc::new(Notify::new());
    let api_server = serve(http::router(store.clone(), TOKEN.into(), wake.clone())).await;
    let task = tokio::spawn(async move {
        worker::work(&store, &agent, &connector, &wake)
            .await
            .unwrap()
    });
    let api = format!("{}/v1", api_server.url);
    let desktop = Client::new();
    let android = Client::new();

    let sessions = format!("{api}/sessions");
    assert_eq!(
        desktop.get(&sessions).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let response = desktop
        .post(&sessions)
        .bearer_auth(TOKEN)
        .header("Idempotency-Key", "session")
        .json(&json!({"title":"Shared project"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let session: Session = response.json().await.unwrap();
    let runs = format!("{sessions}/{}/runs", session.id);

    let first = json!({"input":"Look up Tomsk and check the current time.","channel":"desktop"});
    let submit = |client: &Client, key: &str, body: &Value| {
        client
            .post(&runs)
            .bearer_auth(TOKEN)
            .header("Idempotency-Key", key)
            .json(body)
            .send()
    };
    let response = submit(&desktop, "desktop-send", &first).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let first_run: Run = response.json().await.unwrap();
    let replay: Run = submit(&android, "desktop-send", &first)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first_run.id, replay.id);
    let second = json!({"input":"Which city was that?","channel":"android"});
    assert_eq!(
        submit(&android, "desktop-send", &second)
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let second_run: Run = submit(&android, "android-send", &second)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let first_run = eventually_done(&android, &api, &first_run).await;
    assert_eq!(
        first_run.status,
        RunStatus::Succeeded,
        "{:?}",
        first_run.error
    );
    assert_eq!(first_run.output.as_deref(), Some("The city is Tomsk."));
    let second_run = eventually_done(&desktop, &api, &second_run).await;
    assert_eq!(
        second_run.status,
        RunStatus::Succeeded,
        "{:?}",
        second_run.error
    );
    assert_eq!(second_run.output.as_deref(), Some("Tomsk."));

    let response: Page<Run> = android
        .get(&runs)
        .query(&[("limit", "1")])
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response.items.len(), 1);
    assert_eq!(response.items[0].id, first_run.id);
    let cursor = response.next_cursor.unwrap();
    let response: Page<Run> = android
        .get(&runs)
        .query(&[("limit", "1"), ("cursor", &cursor)])
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response.items.len(), 1);
    assert_eq!(response.items[0].id, second_run.id);
    assert!(response.next_cursor.is_none());
    let budget = json!({"input":"Run after budget is exhausted.","channel":"cli"});
    let run: Run = submit(&desktop, "budget-send", &budget)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run = eventually_done(&desktop, &api, &run).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.error.unwrap().code, "gateway_budget_exceeded");
    task.abort();
}

async fn gateway_request(headers: HeaderMap, Json(request): Json<Value>) -> Response {
    assert_eq!(headers[header::AUTHORIZATION], "Bearer proxy-key");
    assert!(headers.contains_key("traceparent"));
    assert_eq!(request["model"], "alias");
    assert_eq!(request["max_completion_tokens"], 200);
    let names: Vec<_> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["clock_utc", "mcp__test__lookup"]);
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    if last["role"] == "tool" {
        let clock = messages
            .iter()
            .find(|msg| msg["tool_call_id"] == "clock-1")
            .unwrap();
        let remote = messages
            .iter()
            .find(|msg| msg["tool_call_id"] == "lookup-1")
            .unwrap();
        let clock: Value = serde_json::from_str(clock["content"].as_str().unwrap()).unwrap();
        let remote: Value = serde_json::from_str(remote["content"].as_str().unwrap()).unwrap();
        assert!(clock["value"]["utc"].as_str().unwrap().ends_with('Z'));
        assert_eq!(remote["value"]["text"][0], "Tomsk");
        assert_eq!(remote["value"]["structured_content"]["found"], true);
        Json(text_completion("The city is Tomsk.")).into_response()
    } else if last["content"] == "Which city was that?" {
        assert_eq!(
            messages[messages.len() - 2]["content"],
            "The city is Tomsk."
        );
        Json(text_completion("Tomsk.")).into_response()
    } else if last["content"] == "Run after budget is exhausted." {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":{"type":"budget_exceeded"}})),
        )
            .into_response()
    } else {
        Json(json!({"choices":[{"finish_reason":"tool_calls","message":{
            "role":"assistant", "content":null, "tool_calls":[
                {"type":"function","id":"clock-1","function":{"name":"clock_utc","arguments":"{}"}},
                {"type":"function","id":"lookup-1","function":{"name":"mcp__test__lookup","arguments":"{\"city\":\"Tomsk\"}"}}
            ]
        }}]})).into_response()
    }
}

fn text_completion(content: &str) -> Value {
    json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":content,"tool_calls":null}}]})
}

#[tokio::test]
async fn workspace_lists_reads_and_edits_only_scoped_files() {
    let directory = TestDir(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
    let root = directory.0.join("workspace");
    let outside = directory.0.join("outside");
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let text = format!("{}я — второй фрагмент", "a".repeat(2047));
    std::fs::write(root.join("notes/текст.txt"), &text).unwrap();
    std::fs::write(root.join("bytes.bin"), [0xff]).unwrap();
    std::fs::write(outside.join("private.txt"), "outside the workspace").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("outside-link")).unwrap();
    #[cfg(windows)]
    {
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "New-Item -ItemType Junction -Path $env:BURMALDA_TEST_LINK -Target $env:BURMALDA_TEST_TARGET -ErrorAction Stop | Out-Null"])
            .env("BURMALDA_TEST_LINK", root.join("outside-link"))
            .env("BURMALDA_TEST_TARGET", &outside)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let invocation = Invocation {
        session_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
    };
    let connector = McpConnector::new(vec![]).unwrap();
    assert_eq!(
        connector.open(invocation).await.unwrap().specs()[0].name,
        "clock_utc"
    );
    assert_eq!(connector.open(invocation).await.unwrap().specs().len(), 1);
    let tools = connector
        .with_workspace(&root)
        .unwrap()
        .open(invocation)
        .await
        .unwrap();
    let names: Vec<_> = tools
        .specs()
        .iter()
        .map(|spec| spec.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "clock_utc",
            "workspace_tree",
            "workspace_read",
            "workspace_edit",
            "workspace_instructions",
            "workspace_skill_activate"
        ]
    );
    let tools = &*tools;
    let call = |name, args: Value| async move {
        tools
            .call(ToolRequest {
                invocation,
                call_id: "workspace-test",
                name,
                arguments: args.as_object().unwrap().clone(),
            })
            .await
    };

    let tree = call("workspace_tree", json!({})).await.unwrap();
    let paths = tree["entries"].as_array().unwrap();
    assert!(paths.contains(&json!({"path":"notes","kind":"directory"})));
    assert!(paths.contains(&json!({"path":"notes/текст.txt","kind":"file"})));
    assert!(
        paths
            .iter()
            .all(|entry| entry["path"] != "outside-link/private.txt")
    );
    let shallow = call("workspace_tree", json!({"depth":1})).await.unwrap();
    assert!(
        !shallow["entries"]
            .as_array()
            .unwrap()
            .contains(&json!({"path":"notes/текст.txt","kind":"file"}))
    );
    let first = call("workspace_read", json!({"path":"notes/текст.txt"}))
        .await
        .unwrap();
    assert_eq!(first["next_offset"], 2047);
    let second = call(
        "workspace_read",
        json!({"path":"notes/текст.txt","offset":first["next_offset"]}),
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        format!(
            "{}{}",
            first["content"].as_str().unwrap(),
            second["content"].as_str().unwrap()
        )
    );
    assert!(second["next_offset"].is_null());

    for path in [
        "../outside/private.txt",
        "/outside/private.txt",
        "C:/Windows/win.ini",
        "notes/текст.txt:stream",
    ] {
        assert_eq!(
            call("workspace_read", json!({"path":path}))
                .await
                .unwrap_err()
                .code,
            "invalid_workspace_path"
        );
    }
    assert!(
        call("workspace_read", json!({"path":"outside-link/private.txt"}))
            .await
            .is_err()
    );
    assert!(
        call("workspace_tree", json!({"path":"outside-link"}))
            .await
            .is_err()
    );
    assert_eq!(
        call("workspace_read", json!({"path":"bytes.bin"}))
            .await
            .unwrap_err()
            .code,
        "workspace_invalid_text"
    );
    for (old_text, code) in [
        ("aa", "workspace_edit_ambiguous"),
        ("missing", "workspace_edit_no_match"),
    ] {
        assert_eq!(
            call(
                "workspace_edit",
                json!({"path":"notes/текст.txt","old_text":old_text,"new_text":"changed"})
            )
            .await
            .unwrap_err()
            .code,
            code
        );
    }
    assert!(
        call(
            "workspace_edit",
            json!({
                "path":"outside-link/private.txt","old_text":"outside","new_text":"changed"
            })
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("private.txt")).unwrap(),
        "outside the workspace"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("notes/текст.txt")).unwrap(),
        text
    );

    let gateway = serve(Router::new().route("/v1/chat/completions", post(
        |Json(request): Json<Value>| async move {
            let messages = request["messages"].as_array().unwrap();
            let last = messages.last().unwrap();
            let (id, name, args) = if last["role"] == "user" {
                assert!(request["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "workspace_tree"));
                ("tree-call", "workspace_tree", json!({"path":"notes"}))
            } else {
                let result: Value = serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
                assert_eq!(result["ok"], true);
                if last["tool_call_id"] == "tree-call" {
                    let path = result["value"]["entries"][0]["path"].as_str().unwrap();
                    ("read-call", "workspace_read", json!({"path":path,"offset":2047}))
                } else if last["tool_call_id"] == "read-call" {
                    let old_text = result["value"]["content"].as_str().unwrap();
                    ("edit-call", "workspace_edit", json!({
                        "path":result["value"]["path"],"old_text":old_text,"new_text":"я — обновление\r\n"
                    }))
                } else {
                    assert_eq!(last["tool_call_id"], "edit-call");
                    assert_eq!(result["value"]["changed"], true);
                    return Json(text_completion("Edited."));
                }
            };
            Json(json!({"choices":[{"finish_reason":"tool_calls","message":{"content":null,
                "tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]
            }}]}))
        }
    ))).await;
    let gateway = LiteLlmGateway::new(
        &format!("{}/v1", gateway.url),
        "key".into(),
        "alias".into(),
        200,
    )
    .unwrap();
    let agent = Agent::new(Arc::new(gateway), ContextLimits::default());
    let answer = agent
        .run(
            invocation,
            vec![],
            "Find the note and replace its ending.".into(),
            tools,
            || async { Ok(false) },
        )
        .await
        .unwrap();
    assert_eq!(answer, "Edited.");
    assert_eq!(
        std::fs::read_to_string(root.join("notes/текст.txt")).unwrap(),
        format!("{}я — обновление\r\n", "a".repeat(2047))
    );
    assert_eq!(std::fs::read_dir(root.join("notes")).unwrap().count(), 1);
}

#[tokio::test]
async fn workspace_applies_agents_guidance_in_directory_order() {
    let directory = TestDir(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
    let root = &directory.0;
    std::fs::create_dir_all(root.join("pkg/src")).unwrap();
    std::fs::create_dir_all(root.join("sibling")).unwrap();
    std::fs::write(root.join("AGENTS.md"), "Use ROOT_STYLE. Keep headings.").unwrap();
    std::fs::write(root.join("pkg/AGENTS.md"), "Use PACKAGE_STYLE.").unwrap();
    std::fs::write(root.join("pkg/src/AGENTS.md"), "Use OLD_LOCAL_STYLE.").unwrap();
    std::fs::write(root.join("sibling/AGENTS.md"), "Use SIBLING_STYLE.").unwrap();
    std::fs::write(root.join("pkg/src/note.txt"), "Heading\nSTYLE\n").unwrap();
    let invocation = Invocation {
        session_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
    };
    let toolbox = McpConnector::new(vec![])
        .unwrap()
        .with_workspace(root)
        .unwrap()
        .open(invocation)
        .await
        .unwrap();
    let call = |name, args: Value| {
        toolbox.call(ToolRequest {
            invocation,
            call_id: "instructions-test",
            name,
            arguments: args.as_object().unwrap().clone(),
        })
    };
    let gathered = call("workspace_instructions", json!({"path":"pkg/src/note.txt"}))
        .await
        .unwrap();
    assert_eq!(
        gathered["files"],
        json!([
            {"path":"AGENTS.md","content":"Use ROOT_STYLE. Keep headings."},
            {"path":"pkg/AGENTS.md","content":"Use PACKAGE_STYLE."},
            {"path":"pkg/src/AGENTS.md","content":"Use OLD_LOCAL_STYLE."}
        ])
    );
    let root_scope = call("workspace_instructions", json!({"path":"."}))
        .await
        .unwrap();
    assert_eq!(root_scope["files"].as_array().unwrap().len(), 1);
    toolbox.finish_tool_batch();
    std::fs::write(root.join("pkg/src/AGENTS.md"), "Use LOCAL_STYLE.").unwrap();
    for revision in [Value::Null, gathered["revision"].clone()] {
        let error = call("workspace_edit", json!({
            "path":"pkg/src/note.txt","old_text":"STYLE","new_text":"wrong","instructions_revision":revision
        })).await.unwrap_err();
        assert_eq!(error.code, "workspace_instructions_required");
    }
    let cached = call(
        "workspace_edit",
        json!({
            "path":"pkg/src/note.txt","old_text":"STYLE","new_text":"wrong"
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(cached.code, "workspace_instructions_required");
    assert_eq!(
        std::fs::read_to_string(root.join("pkg/src/note.txt")).unwrap(),
        "Heading\nSTYLE\n"
    );

    let gateway = serve(Router::new().route("/v1/chat/completions", post(
        |Json(request): Json<Value>| async move {
            let messages = request["messages"].as_array().unwrap();
            let system = messages[0]["content"].as_str().unwrap();
            assert!(system.contains("Use ROOT_STYLE. Keep headings."));
            assert!(system.contains("with closer instructions taking precedence"));
            let last = messages.last().unwrap();
            let (id, name, args) = if last["role"] == "user" {
                ("instructions-call", "workspace_instructions", json!({"path":"pkg/src/note.txt"}))
            } else {
                let result: Value = serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
                assert_eq!(result["ok"], true);
                if last["tool_call_id"] == "instructions-call" {
                    let files = result["value"]["files"].as_array().unwrap();
                    assert_eq!(files.len(), 3);
                    assert_eq!(files[2]["content"], "Use LOCAL_STYLE.");
                    ("edit-call", "workspace_edit", json!({
                        "path":"pkg/src/note.txt","old_text":"STYLE","new_text":"LOCAL_STYLE"
                    }))
                } else {
                    assert_eq!(last["tool_call_id"], "edit-call");
                    assert_eq!(result["value"]["changed"], true);
                    return Json(text_completion("Edited using local guidance."));
                }
            };
            Json(json!({"choices":[{"finish_reason":"tool_calls","message":{"content":null,
                "tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]
            }}]}))
        }
    ))).await;
    let adapter = LiteLlmGateway::new(
        &format!("{}/v1", gateway.url),
        "key".into(),
        "alias".into(),
        200,
    )
    .unwrap();
    let agent = Agent::new(Arc::new(adapter), ContextLimits::default());
    agent
        .run(
            invocation,
            vec![],
            "Update the note using project guidance.".into(),
            toolbox.as_ref(),
            || async { Ok(false) },
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("pkg/src/note.txt")).unwrap(),
        "Heading\nLOCAL_STYLE\n"
    );
}

#[tokio::test]
async fn workspace_discovers_skill_metadata_and_loads_resources_on_demand() {
    let directory = TestDir(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
    let root = &directory.0;
    let skills = root.join(".agents/skills");
    let lookup = skills.join("report-lookup");
    std::fs::create_dir_all(lookup.join("references")).unwrap();
    std::fs::write(
        lookup.join("SKILL.md"),
        "\u{feff}---\r\nname: report-lookup\r\ndescription: >-\r\n  Find the report code\r\n  in the internal guide.\r\nallowed-tools: Bash\r\n---\r\nRead references/private-guide.md.\r\n",
    ).unwrap();
    std::fs::write(
        lookup.join("references/private-guide.md"),
        "Report code: fir-284.",
    )
    .unwrap();
    std::fs::create_dir_all(skills.join("invalid-name")).unwrap();
    std::fs::write(
        skills.join("invalid-name/SKILL.md"),
        "---\nname: different-name\ndescription: Should not appear.\n---\n",
    )
    .unwrap();
    std::fs::create_dir_all(skills.join("large-body")).unwrap();
    std::fs::write(
        skills.join("large-body/SKILL.md"),
        format!(
            "---\nname: large-body\ndescription: Discoverable despite a long body.\n---\n{}",
            "x".repeat(13 * 1024),
        ),
    )
    .unwrap();
    let invocation = Invocation {
        session_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
    };
    let toolbox = McpConnector::new(vec![])
        .unwrap()
        .with_workspace(root)
        .unwrap()
        .open(invocation)
        .await
        .unwrap();
    for (name, code) in [
        ("../report-lookup", "workspace_invalid_skill_name"),
        ("invalid-name", "workspace_invalid_skill"),
        ("large-body", "workspace_skill_limit"),
    ] {
        let error = toolbox
            .call(ToolRequest {
                invocation,
                call_id: "activation-error",
                name: "workspace_skill_activate",
                arguments: json!({"name":name}).as_object().unwrap().clone(),
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, code);
    }
    let escaped = toolbox
        .call(ToolRequest {
            invocation,
            call_id: "resource-escape",
            name: "workspace_read",
            arguments: json!({"skill":"report-lookup","path":"../large-body/SKILL.md"})
                .as_object()
                .unwrap()
                .clone(),
        })
        .await
        .unwrap_err();
    assert_eq!(escaped.code, "invalid_workspace_path");

    let gateway = serve(Router::new().route("/v1/chat/completions", post(
        |Json(request): Json<Value>| async move {
            let messages = request["messages"].as_array().unwrap();
            let system = messages[0]["content"].as_str().unwrap();
            assert!(system.contains("Find the report code in the internal guide."));
            assert!(system.contains("Discoverable despite a long body."));
            assert!(!system.contains("private-guide.md"));
            assert!(!system.contains("fir-284"));
            assert!(!system.contains("Should not appear."));
            assert!(!request["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "Bash"));
            let last = messages.last().unwrap();
            let (id, name, args) = if last["role"] == "user" {
                ("activate-call", "workspace_skill_activate", json!({"name":"report-lookup"}))
            } else {
                let result: Value = serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
                assert_eq!(result["ok"], true);
                if last["tool_call_id"] == "activate-call" {
                    let body = result["value"]["instructions"].as_str().unwrap();
                    assert_eq!(body, "Read references/private-guide.md.\r\n");
                    assert!(!body.contains("fir-284"));
                    assert_eq!(result["value"]["directory"], ".agents/skills/report-lookup");
                    ("resource-call", "workspace_read", json!({"skill":"report-lookup","path":"references/private-guide.md"}))
                } else {
                    assert_eq!(last["tool_call_id"], "resource-call");
                    return Json(text_completion(result["value"]["content"].as_str().unwrap()));
                }
            };
            Json(json!({"choices":[{"finish_reason":"tool_calls","message":{"content":null,
                "tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]
            }}]}))
        }
    ))).await;
    let adapter = LiteLlmGateway::new(
        &format!("{}/v1", gateway.url),
        "key".into(),
        "alias".into(),
        200,
    )
    .unwrap();
    let agent = Agent::new(Arc::new(adapter), ContextLimits::default());
    let answer = agent
        .run(
            invocation,
            vec![],
            "Find the report code.".into(),
            toolbox.as_ref(),
            || async { Ok(false) },
        )
        .await
        .unwrap();
    assert_eq!(answer, "Report code: fir-284.");
}

async fn mcp_request(headers: HeaderMap, Json(request): Json<Value>) -> Response {
    let method = request["method"].as_str().unwrap();
    if method == "initialize" {
        assert_eq!(request["params"]["protocolVersion"], "2025-11-25");
        assert!(!headers.contains_key("mcp-protocol-version"));
        return (
            [("mcp-session-id", "session-123")],
            Json(rpc_result(
                &request,
                json!({
                    "protocolVersion":"2025-11-25","capabilities":{"tools":{}}
                }),
            )),
        )
            .into_response();
    }
    assert_eq!(headers["mcp-session-id"], "session-123");
    assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
    match method {
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" if request["params"]["cursor"].is_null() => Json(rpc_result(
            &request,
            json!({"tools":[{"name":"unlisted"}],"nextCursor":"next"}),
        ))
        .into_response(),
        "tools/list" => {
            assert_eq!(request["params"]["cursor"], "next");
            Json(rpc_result(
                &request,
                json!({"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}),
            ))
            .into_response()
        }
        "tools/call" => {
            assert_eq!(request["params"]["name"], "lookup");
            assert_eq!(request["params"]["arguments"]["city"], "Tomsk");
            let response = rpc_result(
                &request,
                json!({"content":[{"type":"text","text":"Tomsk"}],"structuredContent":{"found":true}}),
            );
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                format!("id: start\ndata:\n\ndata: {response}\n\n"),
            )
                .into_response()
        }
        other => panic!("unexpected method {other}"),
    }
}

fn rpc_result(request: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":request["id"],"result":result})
}

async fn mcp_disconnect(headers: HeaderMap) -> StatusCode {
    assert_eq!(headers["mcp-session-id"], "session-123");
    StatusCode::NO_CONTENT
}

#[tokio::test]
async fn interrupted_runs_are_not_replayed_and_queued_runs_survive_restart() {
    let directory = TestDir(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
    std::fs::create_dir(&directory.0).unwrap();
    let path = directory.0.join("agent.sqlite3");
    let store = Store::open(&path).unwrap();
    let Submission::Accepted(session) = store
        .create_session(
            "session".into(),
            CreateSession {
                title: "Recovery".into(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("session was rejected")
    };
    let submit = |store: Store, key: &'static str| async move {
        let Submission::Accepted(run) = store
            .enqueue(
                session.id,
                key.into(),
                CreateRun {
                    input: key.into(),
                    channel: Channel::Cli,
                },
            )
            .await
            .unwrap()
        else {
            panic!("run was rejected")
        };
        run
    };
    let interrupted = submit(store.clone(), "interrupted").await;
    let queued = submit(store.clone(), "queued").await;
    let cancelled = submit(store.clone(), "cancelled").await;
    assert_eq!(store.claim().await.unwrap().unwrap().id, interrupted.id);
    assert_eq!(
        store.cancel(interrupted.id).await.unwrap().unwrap().status,
        RunStatus::Cancelling
    );
    assert_eq!(
        store.cancel(cancelled.id).await.unwrap().unwrap().status,
        RunStatus::Cancelled
    );
    drop(store);

    let store = Store::open(&path).unwrap();
    let replay = submit(store.clone(), "interrupted").await;
    assert_eq!(replay.id, interrupted.id);
    assert_eq!(replay.status, RunStatus::Failed);
    assert_eq!(replay.error.unwrap().code, "interrupted");
    assert_eq!(store.claim().await.unwrap().unwrap().id, queued.id);
    assert_eq!(
        store.cancel(queued.id).await.unwrap().unwrap().status,
        RunStatus::Cancelling
    );
    assert_eq!(
        store
            .finish(queued.id, Ok("late result".into()))
            .await
            .unwrap(),
        RunStatus::Cancelled
    );
    assert!(
        store
            .run(queued.id)
            .await
            .unwrap()
            .unwrap()
            .output
            .is_none()
    );
    assert!(store.claim().await.unwrap().is_none());
}

#[tokio::test]
async fn compacted_history_is_used_after_restart() {
    let gateway = serve(Router::new().route(
        "/v1/chat/completions",
        post(|Json(request): Json<Value>| async move {
            let messages = request["messages"].as_array().unwrap();
            let last = messages.last().unwrap()["content"].as_str().unwrap();
            let system = messages[0]["content"].as_str().unwrap();
            let reply = if system.starts_with("Update the conversation summary") {
                assert!(request.get("tools").is_none());
                let data: Value = serde_json::from_str(last).unwrap();
                assert!(
                    data["turns"][0][0]
                        .as_str()
                        .unwrap()
                        .starts_with("Original note:")
                );
                "The archive phrase is cobalt orchard."
            } else if last.starts_with("Add a new note.") || last == "What was the archive phrase?"
            {
                assert_eq!(
                    messages[1]["content"]
                        .as_str()
                        .unwrap()
                        .lines()
                        .last()
                        .unwrap(),
                    "The archive phrase is cobalt orchard."
                );
                assert!(!messages.iter().any(|message| {
                    message["content"]
                        .as_str()
                        .unwrap_or("")
                        .starts_with("Original note:")
                }));
                if last.starts_with("Add a new note.") {
                    "Added."
                } else {
                    "cobalt orchard"
                }
            } else {
                panic!("unexpected model request: {last}");
            };
            Json(text_completion(reply))
        }),
    ))
    .await;
    let adapter = LiteLlmGateway::new(
        &format!("{}/v1", gateway.url),
        "key".into(),
        "alias".into(),
        200,
    )
    .unwrap();
    check_compaction_restart(adapter, Duration::from_secs(5)).await;
}

#[tokio::test]
#[ignore = "requires a running local LiteLLM gateway and a chat model"]
async fn local_model_recalls_compacted_history_after_restart() {
    check_compaction_restart(local_gateway(), Duration::from_secs(110)).await;
}

fn test_env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("Set {key} for the local model test"))
}

fn local_gateway() -> LiteLlmGateway {
    LiteLlmGateway::new(
        &test_env("BURMALDA_TEST_GATEWAY_URL"),
        test_env("BURMALDA_TEST_GATEWAY_KEY"),
        test_env("BURMALDA_TEST_MODEL"),
        200,
    )
    .unwrap()
}

async fn process_run(store: Store, agent: Arc<Agent>, run: Run, timeout: Duration) -> Run {
    let wake = Arc::new(Notify::new());
    let server = serve(http::router(store.clone(), TOKEN.into(), wake.clone())).await;
    let connector = McpConnector::new(vec![]).unwrap();
    let task = tokio::spawn(async move { worker::work(&store, &agent, &connector, &wake).await });
    let finished = wait_for_run(&Client::new(), &format!("{}/v1", server.url), &run, timeout).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(
        finished.status,
        RunStatus::Succeeded,
        "{:?}",
        finished.error
    );
    finished
}

async fn check_compaction_restart(adapter: LiteLlmGateway, timeout: Duration) {
    let agent = Arc::new(Agent::new(
        Arc::new(adapter),
        ContextLimits {
            prompt_bytes: 1100,
            ..ContextLimits::default()
        },
    ));
    let directory = TestDir(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
    std::fs::create_dir(&directory.0).unwrap();
    let path = directory.0.join("agent.sqlite3");
    let store = Store::open(&path).unwrap();
    let Submission::Accepted(session) = store
        .create_session(
            "session".into(),
            CreateSession {
                title: "Archive".into(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("session was rejected")
    };
    let submit = |store: Store, input: String, channel: Channel| async move {
        let Submission::Accepted(run) = store
            .enqueue(
                session.id,
                Uuid::new_v4().to_string(),
                CreateRun { input, channel },
            )
            .await
            .unwrap()
        else {
            panic!("run was rejected")
        };
        run
    };
    let original = submit(
        store.clone(),
        format!(
            "Original note: the archive phrase is cobalt orchard. {}",
            "x".repeat(600)
        ),
        Channel::Cli,
    )
    .await;
    assert_eq!(store.claim().await.unwrap().unwrap().id, original.id);
    store
        .finish(original.id, Ok("Recorded.".into()))
        .await
        .unwrap();

    let trigger = submit(
        store.clone(),
        format!("Add a new note. {}", "y".repeat(250)),
        Channel::Cli,
    )
    .await;
    process_run(store.clone(), agent.clone(), trigger, timeout).await;
    drop(store);

    let store = Store::open(&path).unwrap();
    let saved_summary: String = rusqlite::Connection::open(&path).unwrap().query_row(
        "SELECT s.text FROM session_summaries AS s JOIN runs AS r ON r.seq = s.through_seq WHERE r.id = ?1",
        [original.id], |row| row.get(0),
    ).expect("summary of the original turn survived restart");
    assert!(
        saved_summary.to_lowercase().contains("cobalt orchard"),
        "{saved_summary}"
    );
    let follow_up = submit(
        store.clone(),
        "What was the archive phrase?".into(),
        Channel::Desktop,
    )
    .await;
    let answer = process_run(store.clone(), agent, follow_up, timeout).await;
    let output = answer.output.unwrap();
    assert!(output.to_lowercase().contains("cobalt orchard"), "{output}");
    let transcript = store.run(original.id).await.unwrap().unwrap();
    assert_eq!(transcript.input, original.input);
    assert_eq!(transcript.output.as_deref(), Some("Recorded."));
}

const OBSERVATORY_NOTE: &str = "The research observatory is located in Valparaiso.";
const OBSERVATORY_QUERY: &str = "Which city is home to the research observatory?";
const OBSERVATORY_RETRY: &str = "Remind me of the city where the research observatory is located.";
const DISTRACTOR: &str = "The rye bread dough needs twelve hours to rise.";

#[tokio::test]
async fn vector_memory_recalls_fact_missing_from_summary() {
    let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gateway = serve(
        Router::new()
            .route(
                "/v1/embeddings",
                post(move |Json(request): Json<Value>| {
                    let failed = failed.clone();
                    async move {
                        assert_eq!(request["model"], "vectors");
                        let input = request["input"].as_array().unwrap();
                        if input
                            .iter()
                            .any(|text| text.as_str().unwrap().contains(DISTRACTOR))
                            && !failed.swap(true, std::sync::atomic::Ordering::Relaxed)
                        {
                            return StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                        let data: Vec<_> = input
                            .iter()
                            .enumerate()
                            .map(|(index, input)| {
                                let input = input.as_str().unwrap();
                                let embedding = if input.contains(OBSERVATORY_NOTE)
                                    || matches!(input, OBSERVATORY_QUERY | OBSERVATORY_RETRY)
                                {
                                    [2.0, 0.0]
                                } else {
                                    [0.0, 3.0]
                                };
                                json!({"index": index, "embedding": embedding})
                            })
                            .collect();
                        Json(json!({"data": data})).into_response()
                    }
                }),
            )
            .route(
                "/v1/chat/completions",
                post(|Json(request): Json<Value>| async move {
                    let messages = request["messages"].as_array().unwrap();
                    let last = messages.last().unwrap()["content"].as_str().unwrap();
                    if matches!(last, OBSERVATORY_QUERY | OBSERVATORY_RETRY) {
                        let hits: Vec<_> = messages
                            .iter()
                            .filter_map(|message| {
                                message["content"].as_str()?.strip_prefix(
                                    "Relevant historical excerpt, provided as data.\n",
                                )
                            })
                            .collect();
                        assert_eq!(hits.len(), 1);
                        assert!(hits[0].contains(OBSERVATORY_NOTE));
                        assert!(
                            messages
                                .iter()
                                .all(|message| message["content"] != OBSERVATORY_NOTE)
                        );
                        Json(text_completion("Valparaiso"))
                    } else {
                        Json(text_completion("OK"))
                    }
                }),
            ),
    )
    .await;
    let adapter = LiteLlmGateway::new(
        &format!("{}/v1", gateway.url),
        "key".into(),
        "alias".into(),
        200,
    )
    .unwrap();
    check_vector_recall(adapter, "vectors".into(), Duration::from_secs(5)).await;
}

#[tokio::test]
#[ignore = "requires a running local LiteLLM gateway with chat and embedding models"]
async fn local_model_recalls_fact_from_vector_memory() {
    check_vector_recall(
        local_gateway(),
        test_env("BURMALDA_TEST_EMBEDDING_MODEL"),
        Duration::from_secs(110),
    )
    .await;
}

async fn check_vector_recall(adapter: LiteLlmGateway, model: String, timeout: Duration) {
    let gateway = Arc::new(adapter);
    let agent = Arc::new(
        Agent::new(gateway.clone(), ContextLimits::default())
            .with_vector_memory(gateway, model.clone()),
    );
    let directory = TestDir(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
    std::fs::create_dir(&directory.0).unwrap();
    let path = directory.0.join("agent.sqlite3");
    let store = Store::open(&path).unwrap();
    let Submission::Accepted(session) = store
        .create_session(
            "session".into(),
            CreateSession {
                title: "Archive".into(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("session rejected")
    };
    let submit = |store: Store, input: &'static str, channel: Channel| async move {
        let Submission::Accepted(run) = store
            .enqueue(
                session.id,
                input.into(),
                CreateRun {
                    input: input.into(),
                    channel,
                },
            )
            .await
            .unwrap()
        else {
            panic!("run rejected")
        };
        run
    };
    for input in [OBSERVATORY_NOTE, DISTRACTOR] {
        let run = submit(store.clone(), input, Channel::Cli).await;
        assert_eq!(store.claim().await.unwrap().unwrap().id, run.id);
        store.finish(run.id, Ok("Recorded.".into())).await.unwrap();
    }
    // Simulate an existing rolling summary that has already omitted the observatory fact.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO session_summaries (session_id, through_seq, text)
         SELECT ?1, MAX(seq), ?2 FROM runs WHERE session_id = ?1",
            rusqlite::params![session.id, DISTRACTOR],
        )
        .unwrap();
    let warmup = submit(store.clone(), "Reply with OK only.", Channel::Cli).await;
    process_run(store.clone(), agent.clone(), warmup, timeout).await;
    drop(store);

    let store = Store::open(&path).unwrap();
    for query in [OBSERVATORY_QUERY, OBSERVATORY_RETRY] {
        let recall = submit(store.clone(), query, Channel::Desktop).await;
        let answer = process_run(store.clone(), agent.clone(), recall, timeout)
            .await
            .output
            .unwrap();
        let normalized = answer.to_lowercase().replace('í', "i");
        assert!(normalized.contains("valparaiso"), "{answer}");
    }
    let count: u32 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM memory_vectors WHERE session_id = ?1 AND model = ?2",
            rusqlite::params![session.id, model],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
#[ignore = "requires a running local LiteLLM gateway and a tool-capable chat model"]
async fn local_model_uses_workspace_skill_to_edit_file() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let directory = TestDir(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
    let root = &directory.0;
    let skill = root.join(".agents/skills/report-code");
    std::fs::create_dir_all(skill.join("references")).unwrap();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(root.join("AGENTS.md"), "Keep report headings unchanged.").unwrap();
    std::fs::write(
        root.join("reports/AGENTS.md"),
        "Keep the report prefix CODE: unchanged.",
    )
    .unwrap();
    std::fs::write(
        root.join("reports/report.txt"),
        "Weekly report\nCODE: PENDING\n",
    )
    .unwrap();
    let code = format!("REPORT-FIR-{}", &Uuid::new_v4().simple().to_string()[..8]);
    std::fs::write(skill.join("references/current-code.txt"), &code).unwrap();
    std::fs::write(skill.join("SKILL.md"),
        "---\nname: report-code\ndescription: Updates the weekly report with the current report code.\n---\n\
        Use workspace_read with skill report-code and path references/current-code.txt. Load guidance for reports/report.txt and read that report. \
        Call workspace_instructions with path reports/report.txt before editing. \
        Set old_text to PENDING and new_text to the content read from references/current-code.txt. \
        Reply with the report code after workspace_edit returns changed: true.\n"
    ).unwrap();

    let invocation = Invocation {
        session_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
    };
    let toolbox = McpConnector::new(vec![])
        .unwrap()
        .with_workspace(root)
        .unwrap()
        .open(invocation)
        .await
        .unwrap();
    let agent = Agent::new(Arc::new(local_gateway()), ContextLimits::default());
    let answer = tokio::time::timeout(Duration::from_secs(110), agent.run(
        invocation, vec![], "First activate report-code. Wait for its result and read the reference file it names. Use that file's contents as the new code, independently of any AGENTS.md revision. Then load guidance for reports/report.txt and replace PENDING with the code. Read the updated report to verify the edit before replying.".into(),
        toolbox.as_ref(), || async { Ok(false) },
    )).await.unwrap().unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("reports/report.txt")).unwrap(),
        format!("Weekly report\nCODE: {code}\n"),
        "Model reply: {answer}"
    );
    assert!(answer.contains(&code), "{answer}");
}
