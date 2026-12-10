#![cfg(target_os = "linux")]

use pm_kernel::{
    KernelActor, KernelConfig,
    locks::OpenDecision,
    persistence::DiskFormat,
    session::{ShellCall, ShellReply},
};
use pm_mcp::{Automation, McpSession, app_host::Host, transport::LoopbackServer};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

fn attach(actor: &KernelActor, profile: &Path) {
    let reply = actor
        .handle()
        .shell(ShellCall::AttachLibrary {
            profile: profile.to_owned(),
            format: DiskFormat::V1_3,
            electron_profile: None,
        })
        .wait()
        .expect("kernel actor answers")
        .expect("library attach is accepted");
    assert!(matches!(reply, ShellReply::Library(OpenDecision::Writable)));
}

struct RunningHost {
    _root: Arc<tempfile::TempDir>,
    profile: PathBuf,
    server: Option<LoopbackServer>,
    actor: Option<KernelActor>,
}

impl RunningHost {
    fn new() -> Self {
        let root = Arc::new(tempfile::tempdir().unwrap());
        let profile = root.path().join("profile");
        Self::in_root(root, profile)
    }

    fn in_root(root: Arc<tempfile::TempDir>, profile: PathBuf) -> Self {
        let actor = KernelActor::spawn(KernelConfig {
            journal_root: Some(profile.join("journals")),
            backup_root: Some(profile.join("backups")),
            ..Default::default()
        });
        attach(&actor, &profile);
        let host = Host::new(actor.handle(), profile.clone());
        let automation = Arc::new(Mutex::new(Automation::attached(
            host,
            profile.join("exports"),
        )));
        {
            let mut automation = automation.lock().unwrap();
            automation.agent_workspace = Some(Arc::new(pm_agents::launch::grants::workspace));
            automation.agent_grants = Some(Arc::new(|token: &str| {
                pm_agents::launch::grants::resolve(token).map(|(run, access)| {
                    let access = if access == pm_agents::Access::Editor {
                        "editor"
                    } else {
                        "project"
                    };
                    (run, access.to_owned())
                })
            }));
            automation.agent_projects = Some(Arc::new(pm_agents::launch::grants::project));
        }
        let factory = {
            let automation = automation.clone();
            move || McpSession::new(automation.clone())
        };
        let server = LoopbackServer::start_with(&profile, factory).unwrap();
        Self {
            _root: root,
            profile,
            server: Some(server),
            actor: Some(actor),
        }
    }
}

impl Drop for RunningHost {
    fn drop(&mut self) {
        if let Some(mut server) = self.server.take() {
            server.shutdown();
        }
        if let Some(actor) = self.actor.take() {
            actor.shutdown();
        }
    }
}

struct StdioMcp {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<std::io::Result<String>>,
    _reader: std::thread::JoinHandle<()>,
}

impl StdioMcp {
    fn spawn(profile: &Path, token: Option<&str>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_powermove-native"));
        command
            .arg("--powermove-mcp")
            .arg("--profile")
            .arg(profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(token) = token {
            command.arg("--agent-run").arg(token);
        }
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            _reader: reader,
        }
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        self.stdin.flush().unwrap();
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(10))
            .expect("MCP stdio response timed out")
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        response
    }

    fn close(mut self) {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "MCP stdio process failed: {status}");
    }
}

fn initialize(client: &mut StdioMcp) {
    let response = client.request(
        1,
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}),
    );
    assert_eq!(response["result"]["serverInfo"]["name"], "powermove");
}

fn call_list_projects(client: &mut StdioMcp, id: u64) -> Value {
    client.request(
        id,
        "tools/call",
        json!({"name":"list_projects","arguments":{}}),
    )["result"]
        .clone()
}

#[test]
fn gui_mode_window_binding_places_projects_and_start_session_can_save() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let actor = KernelActor::spawn(KernelConfig {
        journal_root: Some(profile.join("journals")),
        backup_root: Some(profile.join("backups")),
        ..Default::default()
    });
    attach(&actor, &profile);
    let host = Host::new(actor.handle(), profile.clone());
    let _window_changes = host.attach_window(1);
    host.activate_window(1);
    let model = pm_model::json::parse(
        r##"{"name":"GUI Bound","compId":"main","compName":"Composition","w":1280,"h":720,"fps":30,"dur":5,"bg":"#22242B","work":[0,5],"layers":[],"assets":{},"comps":{}}"##,
    )
    .unwrap();
    let opened = host
        .open(
            "gui-bound".into(),
            pm_kernel::session::SessionSource::New(model),
        )
        .unwrap();
    assert_eq!(opened["projectId"], "gui-bound");
    let placed = host
        .claim_placed(1)
        .expect("MCP placed the project in the window");
    host.bind_window(1, Some(placed));

    let automation = Arc::new(Mutex::new(Automation::attached(
        host.clone(),
        profile.join("exports"),
    )));
    let mut session = McpSession::new(automation);
    let started = session.call(
        "start_session",
        json!({"prompt":"GUI window binding fixture"}),
    );
    assert_ne!(
        started["isError"], true,
        "start_session did not see the GUI window project: {started}"
    );
    let started: Value =
        serde_json::from_str(started["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(started["projectId"], "gui-bound");
    let saved = session.call("save_project", json!({}));
    assert_ne!(
        saved["isError"], true,
        "save_project did not reach the bound GUI session: {saved}"
    );
    drop(session);
    actor.shutdown();
}

#[test]
fn linux_tool_catalog_does_not_advertise_missing_engine_tools() {
    let tools = pm_mcp::catalog::served_tools();
    for name in [
        "render_frames",
        "render_effect_lab",
        "probe_media",
        "sample_media_frames",
        "media_contact_sheet",
        "media_waveform",
        "export_video",
        "transcribe_media",
    ] {
        assert!(
            !tools.iter().any(|tool| tool["name"] == name),
            "{name} is advertised without a Linux engine"
        );
    }
    assert!(tools.iter().any(|tool| tool["name"] == "list_projects"));
}

#[test]
fn stdio_launch_proxies_to_the_running_host_and_enforces_grant_lifetime() {
    let host = RunningHost::new();
    let grant =
        pm_agents::launch::grants::issue("linux-stdio-fixture", pm_agents::Access::Editor, None)
            .unwrap();
    let mut client = StdioMcp::spawn(&host.profile, Some(grant.token()));
    initialize(&mut client);
    let tools = client.request(2, "tools/list", json!({}));
    assert!(
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "list_projects")
    );
    let live = call_list_projects(&mut client, 3);
    assert_ne!(live["isError"], true, "live grant was rejected: {live}");
    let token = grant.token().to_owned();
    drop(grant);
    let revoked = call_list_projects(&mut client, 4);
    assert_eq!(revoked["isError"], true);
    assert!(
        revoked["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no longer active"),
        "revoked token outcome: {revoked}"
    );
    assert_eq!(pm_agents::launch::grants::resolve(&token), None);
    client.close();
}

#[test]
fn stdio_launch_attaches_to_a_live_host_despite_a_forged_reservation() {
    let host = RunningHost::new();
    let reservation = host.profile.join("mcp/handoff.json");
    let expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 3_600_000;
    fs::write(
        &reservation,
        json!({
            "version":1,
            "pid":std::process::id(),
            "nonce":"33".repeat(32),
            "expiresAt":expires_at,
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&reservation, fs::Permissions::from_mode(0o600)).unwrap();

    let mut client = StdioMcp::spawn(&host.profile, None);
    initialize(&mut client);
    let listed = call_list_projects(&mut client, 2);
    assert_ne!(
        listed["isError"], true,
        "a live host must win over the forged reservation: {listed}"
    );
    client.close();
}

#[test]
fn stdio_launch_rejects_a_forged_grant_token() {
    let host = RunningHost::new();
    let forged = "00".repeat(32);
    let mut client = StdioMcp::spawn(&host.profile, Some(&forged));
    initialize(&mut client);
    let rejected = call_list_projects(&mut client, 2);
    assert_eq!(rejected["isError"], true);
    assert!(
        rejected["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no longer active"),
        "forged token outcome: {rejected}"
    );
    client.close();
}

#[test]
fn stdio_launch_starts_an_isolated_headless_host_per_profile() {
    let first_root = tempfile::tempdir().unwrap();
    let second_root = tempfile::tempdir().unwrap();
    let first_profile = first_root.path().join("profile-a");
    let second_profile = second_root.path().join("profile-b");
    let mut first = StdioMcp::spawn(&first_profile, None);
    let mut second = StdioMcp::spawn(&second_profile, None);
    initialize(&mut first);
    initialize(&mut second);
    assert_ne!(call_list_projects(&mut first, 2)["isError"], true);
    assert_ne!(call_list_projects(&mut second, 2)["isError"], true);
    let first_descriptor = first_profile.join("mcp/connection.json");
    let second_descriptor = second_profile.join("mcp/connection.json");
    assert!(first_descriptor.exists());
    assert!(second_descriptor.exists());
    let first_owner: Value =
        serde_json::from_slice(&std::fs::read(&first_descriptor).unwrap()).unwrap();
    let second_owner: Value =
        serde_json::from_slice(&std::fs::read(&second_descriptor).unwrap()).unwrap();
    assert_ne!(first_owner["instanceId"], second_owner["instanceId"]);
    first.close();
    second.close();
    assert!(!first_descriptor.exists());
    assert!(!second_descriptor.exists());
}

fn write_fake_provider(path: &Path) {
    fs::write(
        path,
        r##"#!/usr/bin/python3
import json, os, subprocess, sys

def exchange(child, value):
    child.stdin.write(json.dumps(value) + "\n")
    child.stdin.flush()
    line = child.stdout.readline()
    if not line:
        raise RuntimeError("powermove stdio closed")
    return json.loads(line)

def probe(server, capture):
    child = subprocess.Popen(
        [server["command"], *server["args"]],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    initialize = exchange(child, {
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "fake-provider", "version": "1"}},
    })
    listed = exchange(child, {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
    called = exchange(child, {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_projects", "arguments": {}}})
    tools = listed["result"]["tools"]
    with open(capture, "w") as output:
        json.dump({
            "initialized": initialize["result"]["serverInfo"]["name"] == "powermove",
            "toolCount": len(tools),
            "hasListProjects": any(tool["name"] == "list_projects" for tool in tools),
            "callRejected": called["result"].get("isError") is True,
            "serverArgs": server["args"],
        }, output)
    child.stdin.close()
    child.wait(timeout=5)

def powermove_from_claude(args):
    at = args.index("--mcp-config")
    return json.loads(args[at + 1])["mcpServers"]["powermove"]

args = sys.argv[1:]
capture = os.environ["CAPTURE"]
if "app-server" not in args:
    probe(powermove_from_claude(args), capture)
    for line in sys.stdin:
        pass
    sys.exit(0)
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "thread/start":
        probe(msg["params"]["config"]["mcp_servers"]["powermove"], capture)
    if "id" in msg:
        result = {"thread": {"id": "fixture-thread"}} if msg.get("method") == "thread/start" else {}
        print(json.dumps({"id": msg["id"], "result": result}), flush=True)
"##,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn fake_provider_environment(
    root: &Path,
    profile: &Path,
    fake: &Path,
    capture: &Path,
) -> pm_agents::launch::Environment {
    pm_agents::launch::Environment {
        profile: profile.to_owned(),
        executable: PathBuf::from(env!("CARGO_BIN_EXE_powermove-native")),
        vars: BTreeMap::from([
            ("HOME".into(), root.display().to_string()),
            ("CAPTURE".into(), capture.display().to_string()),
            ("CODEX_BINARY".into(), fake.display().to_string()),
            ("CLAUDE_BINARY".into(), fake.display().to_string()),
            ("PM_AGENT_FAKE_KEYCHAIN".into(), "1".into()),
        ]),
        tools: vec!["list_projects".into()],
        composition_tools: vec!["list_projects".into()],
        ..Default::default()
    }
}

fn fake_provider_request(
    provider: pm_agents::Provider,
    workspace: &Path,
) -> pm_agents::launch::Request {
    pm_agents::launch::Request {
        run: format!("linux-{provider:?}-mcp-fixture"),
        provider,
        access: pm_agents::Access::Editor,
        approval: pm_agents::ApprovalMode::Auto,
        computer_consent: false,
        workspace: workspace.to_owned(),
        prompt: "List Powermove projects.".into(),
        model: None,
        effort: None,
        images: vec![],
        files: vec![],
        role: None,
        project: None,
    }
}

fn wait_for_capture(path: &Path) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(bytes) = fs::read(path)
            && let Ok(value) = serde_json::from_slice(&bytes)
        {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "fake provider wrote no MCP evidence"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn detaching_a_window_reroutes_its_unclaimed_mcp_placement_to_another_window() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let actor = KernelActor::spawn(KernelConfig {
        journal_root: Some(profile.join("journals")),
        backup_root: Some(profile.join("backups")),
        ..Default::default()
    });
    attach(&actor, &profile);
    let host = Host::new(actor.handle(), profile.clone());
    let _first_changes = host.attach_window(1);
    let _second_changes = host.attach_window(2);
    host.activate_window(1);
    let model = pm_model::json::parse(
        r##"{"name":"Pending Placement","compId":"main","compName":"Composition","w":1280,"h":720,"fps":30,"dur":5,"bg":"#22242B","work":[0,5],"layers":[],"assets":{},"comps":{}}"##,
    )
    .unwrap();
    host.open(
        "pending-placement".into(),
        pm_kernel::session::SessionSource::New(model),
    )
    .unwrap();
    assert!(host.placed(1).is_some());

    host.detach_window(1);

    let deadline = Instant::now() + Duration::from_secs(2);
    while host.placed(2).is_none() {
        assert!(Instant::now() < deadline, "placement was not rerouted");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(host.placed(1).is_none());
    actor.shutdown();
}

#[test]
fn detaching_a_window_never_displaces_a_newer_pending_placement() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let actor = KernelActor::spawn(KernelConfig {
        journal_root: Some(profile.join("journals")),
        backup_root: Some(profile.join("backups")),
        ..Default::default()
    });
    attach(&actor, &profile);
    let host = Host::new(actor.handle(), profile.clone());
    let _first_changes = host.attach_window(1);
    let _second_changes = host.attach_window(2);
    host.activate_window(1);
    let model = || {
        pm_model::json::parse(
            r##"{"name":"Pending Placement","compId":"main","compName":"Composition","w":1280,"h":720,"fps":30,"dur":5,"bg":"#22242B","work":[0,5],"layers":[],"assets":{},"comps":{}}"##,
        )
        .unwrap()
    };
    host.open(
        "detached-older-placement".into(),
        pm_kernel::session::SessionSource::New(model()),
    )
    .unwrap();
    assert_eq!(
        host.placed(1)
            .as_ref()
            .map(|session| session.project.as_str()),
        Some("detached-older-placement")
    );

    // Hold the transition fence so the detach worker is definitely waiting while
    // the surviving window receives its newer placement.
    let operation = host.try_operation().expect("operation fence is free");
    host.detach_window(1);
    std::thread::sleep(Duration::from_millis(50));
    host.open(
        "surviving-newer-placement".into(),
        pm_kernel::session::SessionSource::New(model()),
    )
    .unwrap();
    assert_eq!(
        host.placed(2)
            .as_ref()
            .map(|session| session.project.as_str()),
        Some("surviving-newer-placement")
    );
    drop(operation);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        assert_ne!(
            host.placed(2)
                .as_ref()
                .map(|session| session.project.as_str()),
            Some("detached-older-placement"),
            "the detached placement displaced the newer pending placement"
        );
        if actor
            .handle()
            .published("detached-older-placement")
            .is_none()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the detached placement was not closed"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        host.placed(2)
            .as_ref()
            .map(|session| session.project.as_str()),
        Some("surviving-newer-placement")
    );
    actor.shutdown();
}

#[test]
fn fake_codex_and_claude_runs_reach_tools_with_their_launch_grants() {
    let host = RunningHost::new();
    for provider in [pm_agents::Provider::Chatgpt, pm_agents::Provider::Claude] {
        let root = tempfile::tempdir().unwrap();
        let fake = root.path().join("provider-runtime");
        let capture = root.path().join("capture.json");
        write_fake_provider(&fake);
        let environment = fake_provider_environment(root.path(), &host.profile, &fake, &capture);
        let handle =
            pm_agents::launch::launch(&environment, fake_provider_request(provider, root.path()))
                .unwrap();
        let evidence = wait_for_capture(&capture);
        assert_eq!(evidence["initialized"], true, "{provider:?} initialize");
        assert_eq!(evidence["hasListProjects"], true, "{provider:?} tools/list");
        assert_eq!(
            evidence["callRejected"], false,
            "{provider:?} valid launch grant was rejected: {evidence}"
        );
        // `--powermove-mcp --profile <dir>`: the run's grant travels in the
        // tool server's environment, never in its argv.
        assert_eq!(
            evidence["serverArgs"],
            serde_json::json!([
                "--powermove-mcp",
                "--profile",
                host.profile.display().to_string()
            ]),
            "{provider:?} exact MCP argv shape keeps the run grant out of argv"
        );
        drop(handle);
    }
}

#[test]
fn gui_handoff_replaces_the_headless_owner_and_stdio_continues_as_a_proxy() {
    let root = Arc::new(tempfile::tempdir().unwrap());
    let profile = root.path().join("profile");
    let mut client = StdioMcp::spawn(&profile, None);
    initialize(&mut client);
    assert_ne!(call_list_projects(&mut client, 2)["isError"], true);
    assert!(profile.join("mcp/connection.json").exists());
    // The second client must already be proxied to the old headless owner; a
    // client first connecting after handoff has no old server session to reset.
    let mut second = StdioMcp::spawn(&profile, None);
    initialize(&mut second);
    assert_ne!(call_list_projects(&mut second, 2)["isError"], true);

    let outcome =
        pm_mcp::transport::request_headless_handoff(&profile, Duration::from_secs(5)).unwrap();
    assert_eq!(outcome, pm_mcp::transport::HandoffOutcome::HandedOff);
    assert!(!profile.join("mcp/connection.json").exists());
    assert!(profile.join("mcp/handoff.json").exists());

    // A second stdio client arriving in the descriptor gap must wait on the
    // reserved GUI transfer and proxy to the replacement host, never win the
    // library lock and become a headless owner itself.
    let mut waiting_client = StdioMcp::spawn(&profile, None);
    initialize(&mut waiting_client);
    let replacement_root = root.clone();
    let replacement_profile = profile.clone();
    let replacement = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        RunningHost::in_root(replacement_root, replacement_profile)
    });
    let waited = call_list_projects(&mut waiting_client, 2);
    assert_ne!(
        waited["isError"], true,
        "client waiting on the handoff reservation did not proxy: {waited}"
    );
    let host = replacement.join().unwrap();
    let descriptor: Value =
        serde_json::from_slice(&fs::read(profile.join("mcp/connection.json")).unwrap()).unwrap();
    assert_eq!(descriptor["pid"], std::process::id());
    assert_ne!(descriptor["pid"], waiting_client.child.id());
    waiting_client.close();
    assert!(profile.join("mcp/connection.json").exists());
    assert!(!profile.join("mcp/handoff.json").exists());

    // Both tools/list and tools/call go through the adaptive owner/proxy layer,
    // and each stdio connection gets exactly one non-replayed reset notice.
    let reset_list = client.request(3, "tools/list", json!({}));
    assert!(
        reset_list["error"]["message"]
            .as_str()
            .unwrap()
            .contains("session reset"),
        "tools/list did not surface the server-side session reset: {reset_list}"
    );
    let interrupted = call_list_projects(&mut second, 3);
    assert_eq!(interrupted["isError"], true);
    assert!(
        interrupted["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("outcome is unknown"),
        "the in-flight proxied call should not be replayed or misrepresented: {interrupted}"
    );
    let reset_call = call_list_projects(&mut second, 4);
    assert_eq!(reset_call["isError"], true);
    assert!(
        reset_call["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("session reset"),
        "tools/call dropped the pending server-side session reset: {reset_call}"
    );
    let listed = client.request(4, "tools/list", json!({}));
    assert!(listed["error"].is_null(), "list did not recover: {listed}");
    let proxied = call_list_projects(&mut client, 5);
    assert_ne!(
        proxied["isError"], true,
        "stdio did not continue after the reset notice: {proxied}"
    );
    let second_recovered = call_list_projects(&mut second, 5);
    assert_ne!(
        second_recovered["isError"], true,
        "second stdio did not continue after the reset notice: {second_recovered}"
    );
    second.close();
    client.close();
    drop(host);
}
