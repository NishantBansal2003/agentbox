//! Test log summaries, quota and tool activity, and page rendering.

use super::*;
use std::io::Write as _;
use std::net::TcpStream;
use std::thread;

const CALL: &[u8] =
    br#"{"type":"assistant","message":{"model":"m","content":[{"type":"tool_use","name":"Bash"}]}}"#;
/// Unix seconds of the time that the event fixtures carry.
const WRITTEN: u64 = 1_798_024_744;

#[test]
fn serve_rejects_other_routes_and_hosts() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let host = address.to_string();
    thread::scope(|scope| {
        scope.spawn(|| serve(&server, None));
        let responses = [
            ("POST /", host.as_str()),
            ("GET /?a", &host),
            ("GET /other", &host),
            ("GET /", "localhost"),
        ]
        .map(|(route, name)| request_page(address, route, name));
        server.unblock();
        for response in responses {
            let response = response.unwrap();
            assert!(response.starts_with("HTTP/1.1 404 "), "{response}");
            assert!(response.ends_with("\r\n\r\n"), "{response}");
        }
    });
}

#[test]
fn serve_lists_retained_runs() {
    let home = retained_run();
    let registry = home.path().join("state/agentbox/gondolin-runs");
    fs::write(registry.join("notes.txt"), "not a registry entry").unwrap();
    fs::create_dir(registry.join("ignored.json")).unwrap();
    let html = dashboard_page(&home);
    let task = home.path().join("run");
    for expected in [
        "<title>run · Stopped</title>".to_owned(),
        "<div class=top><h2>run</h2><span class=\"phase stopped\">Stopped</span>".to_owned(),
        format!(
            "<p class=state><b>Stopped.</b></p><dl class=steps><dt>Continue</dt><dd><code \
             class=copy>agentbox resume {}</code></dd></dl>",
            task.display()
        ),
    ] {
        assert!(html.contains(&expected), "{expected} missing from {html}");
    }
}

#[test]
fn serve_sorts_tasks_and_skips_stale_records() {
    let home = retained_run();
    let registry = home.path().join("state/agentbox/gondolin-runs");
    let broken = home.path().join("a<b>");
    let state = RunState::new(&broken.join(crate::vm::STATE_DIR));
    fs::create_dir_all(state.dir()).unwrap();
    fs::write(state.launch_plan(), "{").unwrap();
    runs::write_json(&registry.join("z.json"), &broken).unwrap();
    runs::write_json(&registry.join("old.json"), &home.path().join("old")).unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("<title>Agentbox · 0 running</title>"));
    assert_eq!(html.matches("<section id=task-").count(), 2);
    let (first, second) = html.split_once("<section id=task-1>").unwrap();
    assert!(first.contains("<section id=task-0>"));
    assert!(first.contains("<h2>a&lt;b&gt;</h2>"));
    assert!(first.contains("<pre>cannot read the saved launch plan"));
    assert!(second.contains("<h2>run</h2>"));
}

#[test]
fn serve_reports_corrupt_registry() {
    let home = retained_run();
    fs::write(
        home.path().join("state/agentbox/gondolin-runs/run.json"),
        "{",
    )
    .unwrap();
    let response = dashboard_response(&home);
    assert!(response.starts_with("HTTP/1.1 500 "));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let error = serde_json::from_str::<PathBuf>("{").unwrap_err();
    assert_eq!(
        body,
        format!("<p>cannot read the Agentbox run registry: {error}</p>")
    );
}

#[test]
fn serve_selected_task_survives_a_disconnected_client() {
    let home = retained_run();
    let task = home.path().join("run");
    fs::write(task.join("out/DONE"), []).unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    write!(
        client,
        "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    drop(client);
    let response = thread::scope(|scope| {
        scope.spawn(|| serve(&server, Some(&task)));
        let result = request_page(address, "GET /", &address.to_string());
        server.unblock();
        result.unwrap()
    });
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(response.contains("<title>run · Done</title>"));
    assert!(response.contains("<p class=state><b>Finished.</b></p>"));
    assert!(response.contains(&format!("<code class=copy>{}/out</code>", task.display())));
}

#[test]
fn serve_highlights_a_blocker() {
    let home = retained_run();
    fs::write(home.path().join("run/out/BLOCKERS.md"), "needs <a> key").unwrap();
    let html = dashboard_page(&home);
    assert!(
        html.contains("<div class=alert><b>Blocker</b><pre>needs &lt;a&gt; key</pre></div>"),
        "{html}"
    );
}

#[test]
fn serve_tells_how_to_continue_an_exited_run() {
    let home = retained_run();
    let task = home.path().join("run");
    let state = task.join(".agentbox-gondolin/run");
    fs::remove_file(state.join("stop")).unwrap();
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(state.join("output.log"))
        .unwrap();
    writeln!(
        log,
        r#"{{"type":"result","is_error":true,"result":"API Error: 502 dns lookup failed"}}"#
    )
    .unwrap();
    writeln!(log, "Gondolin execution failed: <vm> exited").unwrap();
    let path = task.display();
    for (code, expected) in [
        (
            "77",
            format!(
                "<b>The agent's sign-in has expired.</b></p><dl class=steps><dt>Sign in</dt><dd>\
                 <code class=copy>agentbox login {path}</code></dd><dt>Continue</dt>"
            ),
        ),
        (
            "75",
            "<b>Stopped after its last allowed turn without finishing.</b>".to_owned(),
        ),
        (
            "1",
            format!(
                "<b>Exited with code 1.</b></p><div class=problems><div><span class=label>Last \
                 turn failed</span><div><code>API Error: 502 dns lookup failed</code></div></div>\
                 <div><span class=label>Sandbox's last message</span><div><code>Gondolin \
                 execution failed: &lt;vm&gt; exited</code></div></div></div><dl class=steps>\
                 <dt>Read the log</dt><dd><code class=copy>agentbox logs {path}</code></dd><dt>\
                 Continue</dt><dd><code class=copy>agentbox resume {path}</code></dd></dl>"
            ),
        ),
    ] {
        fs::write(state.join("exit"), code).unwrap();
        let html = dashboard_page(&home);
        assert!(
            html.contains(&expected),
            "{code}: {expected} missing from {html}"
        );
    }
}

#[test]
fn serve_shows_progress() {
    let home = retained_run();
    fs::write(home.path().join("run/out/PROGRESS.md"), "unit 01 <done>\n").unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("<h3>Progress</h3>"), "{html}");
    assert!(
        html.contains("<li><time></time><span>unit 01 &lt;done&gt;</span></li>"),
        "{html}"
    );
}

#[test]
fn serve_shows_vm_use_only_while_running() {
    let home = retained_run();
    let state = RunState::of_task(&home.path().join("run")).unwrap();
    let lock = crate::vm::lock_path(&state.worker_lock()).unwrap();
    let running = dashboard_page(&home);
    drop(lock);
    let stopped = dashboard_page(&home);
    let vm = "<div class=card><h3>VM</h3>";
    assert!(running.contains(vm), "{running}");
    assert!(!stopped.contains(vm), "{stopped}");
}

#[test]
fn serve_refreshes_without_closing_expanded_parts() {
    let home = tempfile::tempdir().unwrap();
    let html = dashboard_page(&home);
    for expected in [
        "<noscript><meta http-equiv=refresh content=3></noscript>",
        "for (const d of page.querySelectorAll('details')) d.open = open.has(key(d));",
        "document.body.replaceWith(page.body);",
        "if (!getSelection().isCollapsed) return;",
        "if (top) box.scrollTop = top;",
        "<p id=offline>",
        "<footer>Page updated ",
        " · times in Asia/Kolkata</footer>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
    assert_eq!(html.matches("http-equiv=refresh").count(), 1, "{html}");
}

#[test]
fn serve_handles_a_missing_registry() {
    let home = tempfile::tempdir().unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("<title>Agentbox</title>"), "{html}");
    assert!(html.contains("No retained runs"), "{html}");
}

#[test]
fn update_counts_each_line_once() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    for _ in 0..2 {
        log.as_file().write_all(CALL).unwrap();
        log.as_file().write_all(b"\n").unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
    }
    assert_eq!(summary.summary.recent_tools.len(), 2);
}

#[test]
fn update_waits_for_a_complete_line() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file().write_all(CALL).unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert!(summary.summary.recent_tools.is_empty());
    assert_eq!(summary.offset, 0);
    log.as_file().write_all(b"\n").unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(summary.summary.recent_tools.len(), 1);
    assert_eq!(summary.offset, u64::try_from(CALL.len() + 1).unwrap());
}

#[test]
fn update_restarts_after_truncation() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file()
        .write_all(&[CALL, b"\n", CALL, b"\n"].concat())
        .unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    log.as_file().set_len(0).unwrap();
    let mut file = log.reopen().unwrap();
    file.write_all(&[CALL, b"\n"].concat()).unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(summary.summary.recent_tools.len(), 1);
}

#[test]
fn update_restarts_when_a_new_log_grew_past_the_old_one() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file().write_all(&[CALL, b"\n"].concat()).unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    log.as_file().set_len(0).unwrap();
    let other =
        br#"{"type":"assistant","message":{"model":"n","content":[{"type":"tool_use","name":"Read"}]}}"#;
    let mut file = log.reopen().unwrap();
    file.write_all(&[other.as_slice(), b"\n", other, b"\n"].concat())
        .unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    let tools: Vec<_> = summary
        .summary
        .recent_tools
        .iter()
        .map(|call| call.tool.as_str())
        .collect();
    assert_eq!(tools, ["Read", "Read"]);
}

#[test]
fn update_keeps_only_the_last_bytes_it_read() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    for _ in 0..2 {
        log.as_file().write_all(&[CALL, b"\n"].concat()).unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
    }
    let all = [CALL, b"\n", CALL, b"\n"].concat();
    assert_eq!(summary.tail, all[all.len() - LOG_CHECK_BYTES..]);
}

#[test]
fn update_keeps_the_last_plain_text_line() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file()
        .write_all(b"Gondolin execution failed: disk \x1b[0mfull\n  \n{\"type\":\"system\"}\n")
        .unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(
        summary.summary.sandbox_message.as_deref(),
        Some("Gondolin execution failed: disk [0mfull")
    );
}

#[test]
fn update_records_when_the_log_last_changed() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    summary.update(log.reopen().unwrap()).unwrap();
    let modified = log.as_file().metadata().unwrap().modified().unwrap();
    let expected = modified.duration_since(UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(summary.summary.last_output, Some(expected));
}

#[test]
fn page_title_names_a_single_task_or_counts_running_ones() {
    let task = PathBuf::from("/tasks/scan");
    let running = Some("running".to_owned());
    for (tasks, phases, expected) in [
        (vec![], vec![], "Agentbox"),
        (vec![task.clone()], vec![running.clone()], "scan · Running"),
        (vec![task.clone()], vec![None], "Agentbox · 0 running"),
        (
            vec![task.clone(), task.clone(), task],
            vec![running.clone(), Some("done".to_owned()), running],
            "Agentbox · 2 running",
        ),
    ] {
        assert_eq!(page_title(&tasks, &phases), expected, "{phases:?}");
    }
}

#[test]
fn record_event_keeps_session_after_other_system_events() {
    let summary = summarize(&[
        r#"{"type":"system","subtype":"init","model":"m"}"#.into(),
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#.into(),
        r#"{"type":"system","subtype":"thinking_tokens"}"#.into(),
    ]);
    assert_eq!(summary.activity, "Bash");
    assert_eq!(summary.lead_model.as_deref(), Some("m"));
}

#[test]
fn record_event_records_lead_and_subagent_models() {
    let summary = summarize(&[
        r#"{"type":"system","subtype":"init","model":"init"}"#.into(),
        r#"{"type":"assistant","message":{"model":"lead","content":[]}}"#.into(),
        r#"{"type":"assistant","message":{"model":"<synthetic>","content":[]}}"#.into(),
        r#"{"type":"assistant","parent_tool_use_id":"a","message":{"model":"t","content":[]}}"#
            .into(),
        r#"{"type":"assistant","parent_tool_use_id":"b","message":{"model":"s","content":[]}}"#
            .into(),
        r#"{"type":"assistant","parent_tool_use_id":"a","message":{"model":"u","content":[]}}"#
            .into(),
    ]);
    assert_eq!(summary.lead_model.as_deref(), Some("lead"));
    let models: BTreeMap<_, _> = summary
        .subagent_models
        .iter()
        .map(|(call, model)| (call.as_str(), model.as_str()))
        .collect();
    assert_eq!(models, BTreeMap::from([("a", "u"), ("b", "s")]));
}

#[test]
fn record_event_gives_a_resumed_subagent_the_model_of_its_first_call() {
    let start = |call: &str| {
        format!(
            r#"{{"type":"system","subtype":"task_started","task_id":"x","tool_use_id":"{call}","task_type":"local_agent"}}"#
        )
    };
    let message = |model: &str| {
        format!(
            r#"{{"type":"assistant","parent_tool_use_id":"first","message":{{"model":"{model}","content":[]}}}}"#
        )
    };
    let mut summary = summarize(&[
        start("first"),
        message("m"),
        task_finished("x", "completed"),
        start("resume"),
    ]);
    let resumed = summary.tasks.last().unwrap();
    assert_eq!(resumed.call.as_deref(), Some("first"));
    assert_eq!(summary.task_model(resumed), Some("m"));
    summary.record_event(&LogEvent::parse(message("n").as_bytes()).unwrap());
    assert_eq!(summary.task_model(summary.tasks.last().unwrap()), Some("n"));
}

#[test]
fn record_event_updates_the_resumed_task() {
    let summary = summarize(&[
        task_started("x", "local_agent", "first"),
        task_finished("x", "completed"),
        task_started("x", "local_agent", "resume"),
        r#"{"type":"system","subtype":"task_progress","task_id":"x","description":"Running ls"}"#
            .into(),
        task_finished("x", "failed"),
    ]);
    let states: Vec<_> = summary
        .tasks
        .iter()
        .map(|task| {
            (
                task.progress.as_deref(),
                task.status.as_deref(),
                task.finished,
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            (None, Some("completed"), true),
            (Some("Running ls"), Some("failed"), true),
        ]
    );
}

#[test]
fn record_event_tracks_the_turn_and_its_session_start() {
    let summary = summarize(&[
        r#"{"agentbox":"running","agent":"claude","turn":2}"#.into(),
        r#"{"type":"system","subtype":"init","model":"m","written_at":"2026-12-23T11:19:04.789Z"}"#
            .into(),
    ]);
    assert_eq!(
        (summary.turn, summary.turn_started),
        (Some(2), Some(WRITTEN))
    );
}

#[test]
fn record_event_tracks_the_turn_limit() {
    let summary = summarize(&[
        r#"{"agentbox":"running","agent":"claude","turn":1,"turns":8}"#.into(),
        r#"{"agentbox":"running","agent":"claude","turn":2}"#.into(),
    ]);
    assert_eq!((summary.turn, summary.turn_limit), (Some(2), None));
    let summary =
        summarize(&[r#"{"agentbox":"running","agent":"claude","turn":3,"turns":8}"#.into()]);
    assert_eq!((summary.turn, summary.turn_limit), (Some(3), Some(8)));
}

#[test]
fn record_event_keeps_the_error_of_the_latest_failed_turn() {
    let failed = r#"{"type":"result","is_error":true,"result":"API Error: 502"}"#;
    let succeeded = r#"{"type":"result","is_error":false,"result":"done"}"#;
    let codex = r#"{"type":"turn.failed","error":{"message":"stream lost"}}"#;
    for (lines, expected) in [
        (vec![failed], Some("API Error: 502")),
        (vec![failed, succeeded], None),
        (vec![succeeded, codex], Some("stream lost")),
        (
            vec![failed, r#"{"agentbox":"retry","until":5}"#],
            Some("API Error: 502"),
        ),
    ] {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(
            summarize(&lines).turn_error.as_deref(),
            expected,
            "{lines:?}"
        );
    }
}

#[test]
fn record_event_forgets_the_last_turns_failure_when_a_turn_starts() {
    let mut summary =
        summarize(&[r#"{"type":"result","is_error":true,"result":"API Error: 502"}"#.into()]);
    summary.record_text(b"Gondolin execution failed");
    summary.record_event(
        &LogEvent::parse(br#"{"agentbox":"running","agent":"claude","turn":2}"#).unwrap(),
    );
    assert_eq!((summary.turn_error, summary.sandbox_message), (None, None));
}

#[test]
fn record_event_starts_the_run_at_the_first_timed_event() {
    let summary = summarize(&[
        r#"{"agentbox":"running","agent":"claude","turn":1}"#.into(),
        r#"{"type":"system","subtype":"thinking_tokens"}"#.into(),
        tool_call("Bash", "toolu_1", r#"{"command":"ls"}"#),
        r#"{"type":"system","subtype":"init","written_at":"2026-12-23T12:00:00Z"}"#.into(),
    ]);
    assert_eq!(summary.run_started, Some(WRITTEN));
}

#[test]
fn record_event_names_who_made_each_tool_call() {
    let summary = summarize(&[
        tool_call(
            "Agent",
            "toolu_agent",
            r#"{"description":"Unit 02 hunter"}"#,
        ),
        subagent_call("toolu_agent", "toolu_2"),
        subagent_call("toolu_gone", "toolu_3"),
    ]);
    let agents: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| call.agent.as_str())
        .collect();
    assert_eq!(agents, ["lead", "Unit 02 hunter", "subagent"]);
}

#[test]
fn record_event_names_a_resumed_subagent_by_its_first_call() {
    let summary = summarize(&[
        tool_call(
            "Agent",
            "toolu_agent",
            r#"{"description":"Unit 14 reproduction"}"#,
        ),
        tool_call(
            "SendMessage",
            "toolu_resume",
            r#"{"description":"Resume unit 14"}"#,
        ),
        subagent_call("toolu_agent", "toolu_2"),
    ]);
    assert_eq!(summary.recent_tools[2].agent, "Unit 14 reproduction");
}

#[test]
fn record_event_names_only_subagents_the_lead_started() {
    let summary = summarize(&[
        r#"{"type":"assistant","parent_tool_use_id":"toolu_lead","message":{"content":[{"type":"tool_use","id":"toolu_nested","name":"Agent","input":{"description":"nested"}}]}}"#.into(),
        tool_call("Read", "toolu_read", r#"{"file_path":"/a"}"#),
    ]);
    assert!(summary.subagents.is_empty(), "{:?}", summary.subagents);
}

#[test]
fn record_event_lists_a_codex_item_once() {
    let mut summary = RunSummary::default();
    for line in [
        br#"{"type":"item.started","item":{"type":"command_execution"}}"#.as_slice(),
        br#"{"type":"item.completed","item":{"type":"command_execution"}}"#,
    ] {
        summary.record_event(&LogEvent::parse(line).unwrap());
        assert_eq!(
            summary.recent_tools.len(),
            1,
            "{}",
            String::from_utf8_lossy(line)
        );
    }
    assert_eq!(summary.activity, "command_execution");
}

#[test]
fn record_event_updates_activity_for_completion_without_a_start() {
    let summary =
        summarize(&[r#"{"type":"item.completed","item":{"type":"command_execution"}}"#.into()]);
    assert_eq!(summary.activity, "command_execution");
    assert_eq!(summary.recent_tools.len(), 0);
}

#[test]
fn record_event_ignores_text_replies_in_recent_tools() {
    let summary = summarize(&[
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#.into(),
    ]);
    assert!(summary.recent_tools.is_empty());
    assert_eq!(summary.activity, "responding");
}

#[test]
fn record_event_keeps_the_latest_tool_calls() {
    let lines: Vec<_> = (0..=TOOL_HISTORY)
        .map(|index| {
            tool_call(
                "Bash",
                &format!("toolu_{index}"),
                &format!(r#"{{"command":"echo {index}"}}"#),
            )
        })
        .collect();
    let summary = summarize(&lines);
    let commands: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| call.command.as_deref().unwrap())
        .collect();
    let expected: Vec<_> = (1..=TOOL_HISTORY)
        .map(|index| format!("echo {index}"))
        .collect();
    assert_eq!(commands, expected);
}

#[test]
fn record_event_cuts_long_commands() {
    let command = "é".repeat(COMMAND_CHARS + 1);
    let summary = summarize(&[tool_call(
        "Bash",
        "toolu_1",
        &format!(r#"{{"command":"{command}"}}"#),
    )]);
    let kept = summary.recent_tools[0].command.as_deref().unwrap();
    assert_eq!(kept.chars().count(), COMMAND_CHARS);
}

#[test]
fn record_event_marks_the_failed_call() {
    let summary = summarize(&[
        tool_call("Bash", "toolu_1", r#"{"command":"make"}"#),
        tool_call("Bash", "toolu_2", r#"{"command":"ls"}"#),
        tool_result("toolu_1", r#"[{"type":"text","text":"exit 2"}]"#),
    ]);
    let errors: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| call.error.as_deref())
        .collect();
    assert_eq!(errors, [Some("exit 2"), None]);
}

#[test]
fn record_event_tracks_subagents_and_background_commands() {
    let summary = summarize(&[
        task_started("a", "local_agent", "Unit 02 hunter"),
        task_started("b", "local_bash", "docker build"),
        task_started("c", "foreground", "ls"),
        task_finished("a", "completed"),
        task_finished("unknown", "completed"),
    ]);
    let tasks: Vec<_> = summary
        .tasks
        .iter()
        .map(|task| {
            (
                task.id.as_str(),
                task.subagent,
                task.finished,
                task.status.as_deref(),
                task.started,
                task.ended,
            )
        })
        .collect();
    assert_eq!(
        tasks,
        [
            (
                "a",
                true,
                true,
                Some("completed"),
                Some(WRITTEN),
                Some(WRITTEN + 656)
            ),
            ("b", false, false, None, Some(WRITTEN), None),
        ]
    );
}

#[test]
fn record_event_records_what_a_subagent_does_now() {
    let summary = summarize(&[
        task_started("a", "local_agent", "Unit 02 hunter"),
        r#"{"type":"system","subtype":"task_progress","task_id":"a","description":"Running ls"}"#
            .into(),
        r#"{"type":"system","subtype":"task_progress","task_id":"gone","description":"x"}"#.into(),
    ]);
    assert_eq!(summary.tasks[0].progress.as_deref(), Some("Running ls"));
}

#[test]
fn record_event_keeps_the_reason_only_for_a_failed_task() {
    let summary = summarize(&[
        task_started("a", "local_agent", "x"),
        task_started("b", "local_bash", "x"),
        r#"{"type":"system","subtype":"task_notification","task_id":"a","status":"failed","summary":"limit hit"}"#.into(),
        r#"{"type":"system","subtype":"task_notification","task_id":"b","status":"completed","summary":"x"}"#.into(),
    ]);
    let failures: Vec<_> = summary
        .tasks
        .iter()
        .map(|task| task.failure.as_deref())
        .collect();
    assert_eq!(failures, [Some("limit hit"), None]);
}

#[test]
fn record_event_keeps_running_tasks_and_the_latest_finished() {
    let running = "running";
    let mut lines = vec![task_started(running, "local_agent", "x")];
    for index in 0..=FINISHED_TASKS {
        let id = index.to_string();
        lines.push(task_started(&id, "local_bash", "x"));
        lines.push(task_finished(&id, "completed"));
    }
    let summary = summarize(&lines);
    let ids: Vec<_> = summary.tasks.iter().map(|task| task.id.clone()).collect();
    let mut expected = vec![running.to_owned()];
    expected.extend((1..=FINISHED_TASKS).map(|index| index.to_string()));
    assert_eq!(ids, expected);
}

#[test]
fn record_event_keeps_quota_usage_missing_from_a_later_report() {
    let summary = summarize(&[
        r#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":100,"unifiedWindows":{"five_hour":{"utilization":0.35,"resetsAt":100}}}}"#.into(),
        r#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":200}}"#.into(),
    ]);
    let quota = &summary.quotas["five_hour"];
    assert_eq!((quota.used, quota.reset), (Some(0.35), Some(200)));
}

#[test]
fn render_activity_describes_work_in_words() {
    let summary = summarize(&[tool_call("Read", "toolu_1", r#"{"file_path":"/a"}"#)]);
    let mut html = String::new();
    summary.render_activity(&mut html, 100, &TimeZone::UTC);
    assert_eq!(html, "<p class=state><b>Reading a file</b></p>");
}

#[test]
fn render_activity_shows_the_next_turn_and_the_fullest_quota() {
    let summary = summarize(&[
        r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":1.0},"seven_day":{"utilization":0.73}}}}"#.into(),
        r#"{"agentbox":"waiting_for_limit","until":4500}"#.into(),
    ]);
    let mut html = String::new();
    summary.render_activity(&mut html, 900, &TimeZone::UTC);
    assert_eq!(
        html,
        "<p class=state><b>Waiting for the usage limit to reset</b> · next turn at \
         1:15 AM (in 1 h 0 min) · 5-hour limit 100% used</p>"
    );
}

#[test]
fn render_activity_ignores_quotas_past_their_reset() {
    let summary = summarize(&[
        r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":1.0,"resetsAt":800},"seven_day":{"utilization":0.4,"resetsAt":9000}}}}"#.into(),
        r#"{"agentbox":"waiting_for_limit","until":4500}"#.into(),
    ]);
    let mut html = String::new();
    summary.render_activity(&mut html, 900, &TimeZone::UTC);
    assert!(html.contains(" · Weekly limit 40% used</p>"), "{html}");
}

#[test]
fn render_activity_names_no_quota_outside_a_limit_wait() {
    let summary = summarize(&[
        r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":1.0}}}}"#.into(),
        r#"{"agentbox":"retry","until":960}"#.into(),
    ]);
    let mut html = String::new();
    summary.render_activity(&mut html, 900, &TimeZone::UTC);
    assert!(!html.contains("used"), "{html}");
}

#[test]
fn render_activity_shows_why_a_turn_failed_before_a_retry() {
    let failed =
        r#"{"type":"result","is_error":true,"result":"API Error: 502\ndns lookup failed"}"#;
    for (phase, shown) in [("retry", true), ("waiting_for_limit", false)] {
        let summary = summarize(&[
            failed.to_owned(),
            format!(r#"{{"agentbox":"{phase}","until":960}}"#),
        ]);
        let mut html = String::new();
        summary.render_activity(&mut html, 900, &TimeZone::UTC);
        let error = "<div class=problems><div><span class=label>Last turn failed</span><div>\
                     <details><summary><code>API Error: 502</code> …</summary>";
        assert_eq!(html.contains(error), shown, "{phase}: {html}");
    }
}

#[test]
fn render_last_turn_alert_starts_at_the_limit() {
    for (turn, limit, shown) in [
        (Some(7), Some(8), false),
        (Some(8), Some(8), true),
        (Some(8), None, false),
        (None, Some(8), false),
    ] {
        let summary = RunSummary {
            turn,
            turn_limit: limit,
            ..RunSummary::default()
        };
        let mut html = String::new();
        summary.render_last_turn_alert(&mut html);
        assert_eq!(
            html.contains("<b>This is the last allowed turn.</b>"),
            shown,
            "{turn:?} of {limit:?}"
        );
    }
}

#[test]
fn render_failed_subagents_lists_failures_of_this_session() {
    let summary = summarize(&[
        task_started("old", "local_agent", "Unit 01 hunter"),
        failed_task("old", "2026-12-23T11:20:00Z"),
        r#"{"type":"system","subtype":"init","written_at":"2026-12-23T11:25:00Z"}"#.into(),
        task_started("new", "local_agent", "Unit 02 hunter"),
        failed_task("new", "2026-12-23T11:30:00Z"),
        task_started("ok", "local_agent", "Unit 03 hunter"),
        task_finished("ok", "completed"),
        task_started("cmd", "local_bash", "make"),
        failed_task("cmd", "2026-12-23T11:30:00Z"),
    ]);
    let mut html = String::new();
    summary.render_failed_subagents(&mut html, WRITTEN + 716);
    assert_eq!(
        html,
        "<div class=alert><b>Subagents that failed in this session</b><div>Unit 02 hunter \
         · ended 1 min ago</div><div class=error><code>limit hit</code></div></div>"
    );
}

#[test]
fn render_failed_subagents_shows_nothing_without_failures() {
    let summary = summarize(&[
        task_started("a", "local_agent", "x"),
        task_finished("a", "completed"),
    ]);
    let mut html = String::new();
    summary.render_failed_subagents(&mut html, 100);
    assert_eq!(html, "");
}

#[test]
fn run_tiles_shows_the_session_only_while_working() {
    for (running, retry_at, expected) in [
        (
            true,
            None,
            vec!["Run started", "Turn", "Current session", "Progress updated"],
        ),
        (
            true,
            Some(8000),
            vec!["Run started", "Turn", "Progress updated"],
        ),
        (false, None, vec!["Run started", "Turn", "Progress updated"]),
    ] {
        let summary = RunSummary {
            run_started: Some(100),
            turn: Some(2),
            turn_started: Some(3700),
            retry_at,
            ..RunSummary::default()
        };
        let progress = ("done".to_owned(), Some(7000));
        let tiles = run_tiles(
            Some(&summary),
            Some(&progress),
            running,
            7300,
            &TimeZone::UTC,
        );
        let labels: Vec<_> = tiles.iter().map(|tile| tile.label).collect();
        assert_eq!(labels, expected, "running {running}, retry {retry_at:?}");
    }
}

#[test]
fn run_tiles_shows_ages_and_times() {
    let summary = RunSummary {
        run_started: Some(100),
        turn_started: Some(3700),
        ..RunSummary::default()
    };
    let progress = ("done".to_owned(), Some(7000));
    let tiles = run_tiles(Some(&summary), Some(&progress), true, 7300, &TimeZone::UTC);
    let shown: Vec<_> = tiles
        .iter()
        .map(|tile| (tile.value.as_str(), tile.note.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("2 h 0 min ago", "12:01 AM"),
            ("1 h 0 min", "started 1:01 AM"),
            ("5 min ago", "1:56 AM")
        ]
    );
}

#[test]
fn run_tiles_skips_what_is_unknown() {
    let progress = ("done".to_owned(), None);
    let tiles = run_tiles(None, Some(&progress), true, 100, &TimeZone::UTC);
    assert!(tiles.is_empty());
}

#[test]
fn turn_tile_counts_the_turns_left() {
    for (turn, limit, value, note) in [
        (6, Some(8), "6 of 8", "2 more allowed"),
        (7, Some(8), "7 of 8", "1 more allowed"),
        (8, Some(8), "8 of 8", "the last allowed turn"),
        (9, Some(8), "9 of 8", "the last allowed turn"),
        (3, None, "3", ""),
    ] {
        let tile = turn_tile(turn, limit);
        assert_eq!(
            (tile.label, tile.value.as_str(), tile.note.as_str()),
            ("Turn", value, note),
            "{turn} of {limit:?}"
        );
    }
}

#[test]
fn render_tiles_escapes_each_tile() {
    let mut html = String::new();
    render_tiles(&mut html, &[]);
    assert_eq!(html, "");
    let tile = Tile {
        label: "Turn",
        value: "<1>".into(),
        note: "&".into(),
    };
    render_tiles(&mut html, &[tile]);
    assert_eq!(
        html,
        "<div class=tiles><div class=tile><span class=label>Turn</span><b>&lt;1&gt;</b>\
         <span class=note>&amp;</span></div></div>"
    );
}

#[test]
fn render_work_lists_running_tasks_and_collapses_finished_ones() {
    let summary = summarize(&[
        task_started("a", "local_agent", "Unit 02 hunter"),
        task_started("b", "local_bash", "docker build"),
        task_started("c", "local_agent", "Unit 03 hunter"),
        task_started("d", "local_bash", "ls"),
        task_finished("d", "completed"),
        task_finished("a", "completed"),
        r#"{"type":"system","subtype":"task_notification","task_id":"b","status":"failed","summary":"Exit code 1\nno space","written_at":"2026-12-23T11:30:00Z"}"#.into(),
    ]);
    let mut html = String::new();
    summary.render_work(&mut html, WRITTEN + 716, true);
    let order: Vec<_> = ["Unit 03 hunter", "docker build", "Unit 02 hunter"]
        .iter()
        .map(|text| html.find(text).unwrap())
        .collect();
    assert!(order.is_sorted(), "{html}");
    for expected in [
        "<div class=card><h3>Working now</h3><p class=sub>Subagents and background commands \
         still running · 1</p><table><tr><td class=fit><span class=\"kind subagent\">Subagent\
         </span></td><td><span class=name>Unit 03 hunter</span></td><td class=\"fit dim\">11 \
         min</td></tr></table></div>",
        "<details class=card data-key=finished><summary><h3>Finished work</h3><span class=sub>\
         Subagents and background commands that ended, newest first · 1 failed</span></summary>",
        "<tr class=failed><td class=fit><span class=kind>Command</span></td><td><code>docker \
         build</code><div class=error><details><summary><code>exit 1: no space</code> …\
         </summary>",
        "<td class=fit><span class=error>failed</span></td><td class=\"fit dim\">10 min</td>\
         <td class=\"fit dim\">1 min ago</td>",
        "<td class=fit><span class=ok>completed</span></td>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
}

#[test]
fn render_work_counts_no_failures() {
    let summary = summarize(&[
        task_started("d", "local_bash", "ls"),
        task_finished("d", "stopped"),
    ]);
    let mut html = String::new();
    summary.render_work(&mut html, WRITTEN + 716, true);
    for expected in [
        "newest first · none failed</span>",
        "<td class=fit><span class=dim>stopped</span></td>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
}

#[test]
fn render_work_marks_tasks_cut_off_by_a_stop() {
    let summary = summarize(&[task_started("a", "local_agent", "Unit 14 reproduction")]);
    let mut html = String::new();
    summary.render_work(&mut html, WRITTEN + 3600, false);
    assert!(
        html.starts_with(
            "<div class=card><h3>Left unfinished</h3><p class=sub>Subagents and background \
             commands that were running when the run stopped · 1</p>"
        ),
        "{html}"
    );
    assert!(
        html.contains("<td class=\"fit dim\">started 1 h 0 min ago</td>"),
        "{html}"
    );
}

#[test]
fn render_work_collapses_recent_tool_calls() {
    let summary = summarize(&[
        tool_call("Bash", "toolu_1", r#"{"command":"grep <a> & <b>"}"#),
        tool_result("toolu_1", r#""bad <c>""#),
    ]);
    let mut html = String::new();
    summary.render_work(&mut html, WRITTEN + 120, true);
    for expected in [
        "<details class=card data-key=tools><summary><h3>Recent actions</h3><span class=sub>\
         Tool calls by the lead and subagents, newest first · latest 2 min ago</span></summary>\
         <table><tr><th>When</th><th>Who</th><th>What it ran</th></tr>",
        "<tr class=\"failed\"><td class=\"fit dim\">2 min ago</td><td class=\"fit dim\">lead\
         </td><td><code>grep &lt;a&gt; &amp; &lt;b&gt;</code><div class=error><code>bad \
         &lt;c&gt;</code></div></td></tr>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
}

#[test]
fn render_work_and_quotas_show_nothing_for_an_empty_summary() {
    let mut html = String::new();
    RunSummary::default().render_work(&mut html, 100, true);
    RunSummary::default().render_quotas(&mut html, 100, &TimeZone::UTC);
    assert_eq!(html, "");
}

#[test]
fn render_quotas_shows_usage_until_the_reset() {
    let summary = summarize(&[
        r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.99,"resetsAt":3600}}}}"#.into(),
    ]);
    for (now, expected) in [
        (
            3599,
            "<div class=meter><div class=row><span>5-hour limit</span><span>99%</span></div>\
             <div class=bar><span class=full style=\"width:99%\"></span></div><div class=note>\
             resets 1:00 AM · in 1 s</div></div>",
        ),
        (
            3600,
            "<div class=meter><div class=row><span>5-hour limit</span></div><div class=note>\
             reset at 1:00 AM · waiting for a new report</div></div>",
        ),
    ] {
        let mut html = String::new();
        summary.render_quotas(&mut html, now, &TimeZone::UTC);
        assert!(
            html.contains(expected),
            "{now}: {expected} missing from {html}"
        );
    }
}

#[test]
fn render_kind_labels_subagents_and_commands() {
    let summary = summarize(&[
        task_started("a", "local_agent", "hunt"),
        task_started("b", "local_bash", "ls"),
    ]);
    for (task, expected) in [
        (
            &summary.tasks[0],
            "<td class=fit><span class=\"kind subagent\">Subagent</span></td>",
        ),
        (
            &summary.tasks[1],
            "<td class=fit><span class=kind>Command</span></td>",
        ),
    ] {
        let mut html = String::new();
        task.render_kind(&mut html);
        assert_eq!(html, expected);
    }
}

#[test]
fn render_what_names_a_subagent_and_its_model() {
    let summary = summarize(&[
        task_started("a", "local_agent", "hunt <1>"),
        task_started("b", "local_bash", "cd /w && ls"),
    ]);
    for (task, model, expected) in [
        (
            &summary.tasks[0],
            Some("m<1>"),
            "<span class=name>hunt &lt;1&gt;</span><span class=chip>m&lt;1&gt;</span>",
        ),
        (
            &summary.tasks[0],
            None,
            "<span class=name>hunt &lt;1&gt;</span>",
        ),
        (
            &summary.tasks[1],
            Some("m"),
            "<code>ls</code> <span class=note>in /w</span>",
        ),
    ] {
        let mut html = String::new();
        task.render_what(&mut html, model);
        assert_eq!(html, expected, "{model:?}");
    }
}

#[test]
fn tool_rows_merges_repeated_calls_up_to_the_limit() {
    let mut lines = vec![tool_call("Read", "toolu_a", r#"{"file_path":"/a"}"#)];
    lines.extend(
        (0..3).map(|index| tool_call("Read", &format!("toolu_{index}"), r#"{"file_path":"/b"}"#)),
    );
    lines.push(tool_result("toolu_2", r#""gone""#));
    let summary = summarize(&lines);
    let rows: Vec<_> = summary
        .tool_rows()
        .iter()
        .map(|(call, count)| (call.id.as_deref().unwrap().to_owned(), *count))
        .collect();
    assert_eq!(
        rows,
        [
            ("toolu_2".to_owned(), 1),
            ("toolu_1".to_owned(), 2),
            ("toolu_a".to_owned(), 1)
        ]
    );
    let lines: Vec<_> = (0..=RECENT_TOOLS)
        .map(|index| {
            tool_call(
                "Read",
                &format!("toolu_{index}"),
                &format!(r#"{{"file_path":"/{index}"}}"#),
            )
        })
        .collect();
    assert_eq!(summarize(&lines).tool_rows().len(), RECENT_TOOLS);
}

#[test]
fn render_tool_call_labels_tools_other_than_the_shell() {
    let call = ToolCall {
        agent: "Unit 02 hunter".into(),
        tool: "Read".into(),
        id: None,
        command: Some("/a.go".into()),
        at: Some(100),
        error: None,
    };
    let mut html = String::new();
    render_tool_call(&mut html, &call, 4, 100 + STALE_SECONDS);
    assert_eq!(
        html,
        "<tr><td class=\"fit dim\">10 min ago</td><td class=\"fit dim\">Unit 02 hunter</td>\
         <td><span class=tool>Read</span><code>/a.go</code> <span class=tool>×4</span></td></tr>"
    );
}

#[test]
fn render_tool_call_greys_out_old_calls() {
    let call = ToolCall {
        agent: "lead".into(),
        tool: "Bash".into(),
        id: None,
        command: Some("cd /w && ls".into()),
        at: Some(100),
        error: Some("Exit code 2\nls: x".into()),
    };
    let mut html = String::new();
    render_tool_call(&mut html, &call, 1, 101 + STALE_SECONDS);
    assert!(
        html.starts_with("<tr class=\"failed old\"><td class=\"fit dim\">10 min ago</td>"),
        "{html}"
    );
    assert!(
        html.contains("<td><code>ls</code> <span class=note>in /w</span><div class=error>"),
        "{html}"
    );
}

#[test]
fn render_header_names_the_task_and_marks_live_output() {
    let summary = RunSummary {
        last_output: Some(95),
        ..RunSummary::default()
    };
    for (phase, summary, expected) in [
        (
            Some("running"),
            Some(&summary),
            "<div class=top><h2>a&lt;b&gt;</h2><span class=\"phase running\">Running</span>\
             <span class=\"live on\">Last output 5 s ago</span></div>",
        ),
        (
            Some("login-required"),
            Some(&summary),
            "<div class=top><h2>a&lt;b&gt;</h2><span class=\"phase login-required\">Sign-in \
             required</span><span class=\"live\">Last output 5 s ago</span></div>",
        ),
        (None, None, "<div class=top><h2>a&lt;b&gt;</h2></div>"),
    ] {
        let mut html = String::new();
        render_header(&mut html, Path::new("/tasks/a<b>"), phase, summary, 100);
        assert_eq!(html, expected, "{phase:?}");
    }
}

#[test]
fn render_settings_lists_the_folder_project_models_and_effort() {
    let plan = plan(
        r#""checkout":"/src/lnd","background":{"stop_marker":"/s","control":"/c","model":"opus","effort":"high","nested_kvm":false,"kernel_args":[]}"#,
    );
    let mut html = String::new();
    render_settings(&mut html, Path::new("/tasks/a<b>"), Some(&plan), None);
    assert_eq!(
        html,
        "<dl><dt>Task folder</dt><dd><code class=copy>/tasks/a&lt;b&gt;</code></dd>\
         <dt>Project</dt><dd><code>/src/lnd</code></dd><dt>Models</dt><dd>lead \
         <span class=chip>opus</span></dd><dt>Effort</dt><dd>high</dd></dl>"
    );
}

#[test]
fn render_settings_shows_a_copied_source_and_only_the_folder_without_a_plan() {
    let mut html = String::new();
    render_settings(
        &mut html,
        Path::new("/t"),
        Some(&plan(r#""source":"/src""#)),
        None,
    );
    assert!(
        html.contains("<dt>Project</dt><dd>copied from <code>/src</code></dd></dl>"),
        "{html}"
    );
    let mut html = String::new();
    render_settings(&mut html, Path::new("/t"), None, None);
    assert_eq!(
        html,
        "<dl><dt>Task folder</dt><dd><code class=copy>/t</code></dd></dl>"
    );
}

#[test]
fn render_models_prefers_the_models_the_log_names() {
    for (subagent_models, expected) in [
        (vec![], "lead <span class=chip>m</span>"),
        (
            vec!["s", "s"],
            "lead <span class=chip>m</span> · subagents <span class=chip>s</span>",
        ),
        (
            vec!["t", "s<1>"],
            "lead <span class=chip>m</span> · subagents <span class=chip>s&lt;1&gt;</span> \
             <span class=chip>t</span>",
        ),
    ] {
        let summary = RunSummary {
            lead_model: Some("m".into()),
            subagent_models: subagent_models
                .iter()
                .enumerate()
                .map(|(call, &model)| (call.to_string(), model.into()))
                .collect(),
            ..RunSummary::default()
        };
        let mut html = String::new();
        render_models(&mut html, Some("opus"), Some(&summary));
        assert_eq!(
            html,
            format!("<dt>Models</dt><dd>{expected}</dd>"),
            "{subagent_models:?}"
        );
    }
}

#[test]
fn render_models_shows_nothing_without_a_model() {
    let mut html = String::new();
    render_models(&mut html, Some(""), None);
    assert_eq!(html, "");
}

#[test]
fn render_problems_labels_each_failure() {
    let mut html = String::new();
    render_problems(&mut html, &[]);
    assert_eq!(html, "");
    render_problems(
        &mut html,
        &[
            ("Last turn failed", "exit 1".into(), "exit 1"),
            ("Sandbox's last message", "a".into(), "a\n<b>"),
        ],
    );
    assert_eq!(
        html,
        "<div class=problems><div><span class=label>Last turn failed</span><div><code>exit 1\
         </code></div></div><div><span class=label>Sandbox's last message</span><div><details>\
         <summary><code>a</code> …</summary><pre class=scroll>a\n&lt;b&gt;</pre></details></div>\
         </div></div>"
    );
}

#[test]
fn render_steps_lists_what_to_run_next() {
    let mut html = String::new();
    render_steps(&mut html, &[]);
    assert_eq!(html, "");
    render_steps(
        &mut html,
        &[
            ("Sign in", "agentbox login /t<1>".into()),
            ("Continue", "agentbox resume /t".into()),
        ],
    );
    assert_eq!(
        html,
        "<dl class=steps><dt>Sign in</dt><dd><code class=copy>agentbox login /t&lt;1&gt;\
         </code></dd><dt>Continue</dt><dd><code class=copy>agentbox resume /t</code></dd></dl>"
    );
}

#[test]
fn render_progress_collapses_earlier_lines() {
    let mut html = String::new();
    render_progress(
        &mut html,
        "1\n2\n1970-01-01T01:00:00Z run <3>\n4",
        7200,
        &TimeZone::UTC,
    );
    assert_eq!(
        html,
        "<div class=card><h3>Progress</h3><p class=sub>What the agent wrote to \
         <code>PROGRESS.md</code>, newest last</p><details class=earlier data-key=progress>\
         <summary>Show 1 earlier entry</summary><ol class=\"timeline scroll\"><li><time>\
         </time><span>1</span></li></ol></details><ol class=\"timeline latest\"><li><time>\
         </time><span>2</span></li><li><time>1:00 AM</time><span>run &lt;3&gt;</span></li>\
         <li><time></time><span>4</span></li></ol></div>"
    );
}

#[test]
fn render_progress_counts_earlier_lines() {
    for (progress, expected) in [
        ("1\n2\n3", None),
        (
            "1\n2\n3\n4\n5",
            Some("<summary>Show 2 earlier entries</summary>"),
        ),
    ] {
        let mut html = String::new();
        render_progress(&mut html, progress, 100, &TimeZone::UTC);
        match expected {
            Some(expected) => assert!(html.contains(expected), "{progress:?}: {html}"),
            None => assert!(!html.contains("<details"), "{progress:?}: {html}"),
        }
    }
}

#[test]
fn split_time_needs_a_leading_rfc_3339_time_and_text() {
    for (line, expected) in [
        (
            "1970-01-01T01:00:00Z unit 01 done",
            Some((3600, "unit 01 done")),
        ),
        ("1970-01-01T06:30:00+05:30  done", Some((3600, "done"))),
        ("1970-01-01T01:00+00 done", Some((3600, "done"))),
        ("1970-01-01T01:00:00Z ", None),
        ("1970-01-01T01:00:00Z", None),
        ("1970-01-01 01:00:00Z done", None),
        ("unit 01 done", None),
        ("1969-12-31T23:59:59Z before", None),
    ] {
        assert_eq!(split_time(line), expected, "{line:?}");
    }
}

#[test]
fn render_vm_shows_use_against_the_limits() {
    let plan = plan(r#""memory_gib":8,"disk_gib":40,"cpus":4"#);
    let usage = VmUse {
        cpu: Some(0.5),
        memory: Some(2 * 1_073_741_824),
        disk: Some(36 * 1_073_741_824),
        disk_growth: Some((1_610_612_736, 3600)),
    };
    let mut html = String::new();
    render_vm(&mut html, &usage, &plan);
    assert_eq!(
        html,
        "<div class=card><h3>VM</h3><p class=sub>Measured on the host</p>\
         <div class=meter><div class=row><span>CPU</span><span>50%</span></div><div class=bar>\
         <span style=\"width:50%\"></span></div><div class=note>of 4 vCPUs</div></div>\
         <div class=meter><div class=row><span>Memory</span><span>25%</span></div><div \
         class=bar><span class=plain style=\"width:25%\"></span></div><div class=note>2.0 GiB \
         of 8 GiB · includes the guest's file cache</div></div>\
         <div class=meter><div class=row><span>Disk image</span><span>90%</span></div><div \
         class=bar><span class=full style=\"width:90%\"></span></div><div class=note>36.0 GiB \
         of 40 GiB · grew 1.5 GiB in the last 1 h 0 min · never shrinks, so the guest may have \
         more free space</div></div></div>"
    );
}

#[test]
fn render_vm_calls_growth_below_a_tenth_of_a_gib_unchanged() {
    const HALF_TENTH_GIB: u64 = (1_u64 << 30).div_ceil(20);
    for (grown, expected) in [
        (0, " · unchanged in the last 10 min · "),
        (HALF_TENTH_GIB - 1, " · unchanged in the last 10 min · "),
        (HALF_TENTH_GIB, " · grew 0.1 GiB in the last 10 min · "),
    ] {
        let usage = VmUse {
            disk: Some(0),
            disk_growth: Some((grown, 600)),
            ..VmUse::default()
        };
        let mut html = String::new();
        render_vm(&mut html, &usage, &plan(""));
        assert!(
            html.contains(expected),
            "{grown}: {expected} missing from {html}"
        );
    }
}

#[test]
fn render_vm_shows_cpu_as_measuring_until_its_second_sample() {
    let usage = VmUse {
        memory: Some(1_073_741_824),
        ..VmUse::default()
    };
    let mut html = String::new();
    render_vm(&mut html, &usage, &plan(r#""cpus":4"#));
    assert!(
        html.contains(
            "<div class=meter><div class=row><span>CPU</span></div><div class=note>measuring… · \
             of 4 vCPUs</div></div>"
        ),
        "{html}"
    );
}

#[test]
fn render_vm_shows_what_it_could_measure() {
    let usage = VmUse {
        disk: Some(1_073_741_824),
        ..VmUse::default()
    };
    let mut html = String::new();
    render_vm(&mut html, &usage, &plan(""));
    for expected in [
        "<span>CPU</span></div><div class=note>of one core</div>",
        "<span>Memory</span></div><div class=note>includes the guest's file cache</div>",
        "<span>Disk image</span></div><div class=note>1.0 GiB · never shrinks",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
}

#[test]
fn render_meter_clamps_the_percentage() {
    for (used, percent) in [(-0.2, "0"), (0.355, "36"), (1.7, "100")] {
        let mut html = String::new();
        render_meter(&mut html, "<n>", Some(used), "", "&");
        assert_eq!(
            html,
            format!(
                "<div class=meter><div class=row><span>&lt;n&gt;</span><span>{percent}%</span>\
                 </div><div class=bar><span style=\"width:{percent}%\"></span></div><div \
                 class=note>&amp;</div></div>"
            ),
            "{used}"
        );
    }
}

#[test]
fn level_marks_warning_and_full_use() {
    for (used, expected) in [
        (None, ""),
        (Some(WARN_USE - 0.001), ""),
        (Some(WARN_USE), "warn"),
        (Some(FULL_USE - 0.001), "warn"),
        (Some(FULL_USE), "full"),
    ] {
        assert_eq!(level(used), expected, "{used:?}");
    }
}

#[test]
fn render_text_expands_text_longer_than_its_headline() {
    for (headline, text, note, expected) in [
        ("ls -la", "  ls -la \n", None, "<code>ls -la</code>"),
        (
            "ls",
            "ls",
            Some("in <w>"),
            "<code>ls</code> <span class=note>in &lt;w&gt;</span>",
        ),
        (
            "cd /x",
            "cd /x\nmake <all>",
            None,
            "<details><summary><code>cd /x</code> …</summary><pre class=scroll>cd /x\nmake \
             &lt;all&gt;</pre>\
             </details>",
        ),
        (
            "make",
            "make\ninstall",
            Some("in /w"),
            "<details><summary><code>make</code> … <span class=note>in /w</span></summary>\
             <pre class=scroll>make\ninstall</pre></details>",
        ),
    ] {
        let mut html = String::new();
        render_text(&mut html, headline, text, note);
        assert_eq!(html, expected, "{text:?}");
    }
}

#[test]
fn render_command_moves_a_leading_cd_after_the_command() {
    let long = "x".repeat(LINE_CHARS + 1);
    let cut_line = "x".repeat(LINE_CHARS);
    for (command, expected) in [
        (
            "cd /w && make",
            "<code>make</code> <span class=note>in /w</span>".to_owned(),
        ),
        ("make", "<code>make</code>".to_owned()),
        (
            long.as_str(),
            format!(
                "<details><summary><code>{cut_line}</code> …</summary><pre class=scroll>{long}\
                 </pre></details>"
            ),
        ),
    ] {
        let mut html = String::new();
        render_command(&mut html, command);
        assert_eq!(html, expected, "{command:?}");
    }
}

#[test]
fn format_time_shows_the_date_of_another_day() {
    let india = TimeZone::fixed(jiff::tz::offset(5));
    for (time, now, zone, seconds, expected) in [
        (WRITTEN, WRITTEN, &TimeZone::UTC, false, "11:19 AM"),
        (WRITTEN, WRITTEN, &TimeZone::UTC, true, "11:19:04 AM"),
        (
            WRITTEN,
            WRITTEN + 86_400,
            &TimeZone::UTC,
            false,
            "Dec 23, 11:19 AM",
        ),
        (WRITTEN, WRITTEN, &india, false, "4:19 PM"),
        (WRITTEN + 46_000, WRITTEN, &india, false, "Dec 24, 5:05 AM"),
        (u64::MAX, WRITTEN, &TimeZone::UTC, false, ""),
    ] {
        assert_eq!(
            format_time(time, now, zone, seconds),
            expected,
            "{time} at {now}"
        );
    }
}

#[test]
fn describe_activity_names_phases_and_tools() {
    for (activity, expected) in [
        ("", "Starting a turn"),
        ("waiting_for_limit", "Waiting for the usage limit to reset"),
        ("stalled", "Paused because recent turns made no progress"),
        ("responding", "Thinking and writing"),
        ("Bash", "Running a shell command"),
        ("command_execution", "Running a shell command"),
        ("Grep", "Searching files"),
        ("Skill", "Using Skill"),
    ] {
        assert_eq!(describe_activity(activity), expected, "{activity:?}");
    }
}

#[test]
fn quota_name_reads_known_windows() {
    for (window, expected) in [
        ("five_hour", "5-hour limit"),
        ("seven_day", "Weekly limit"),
        ("seven_day_opus", "seven day opus"),
    ] {
        assert_eq!(quota_name(window), expected, "{window}");
    }
}

#[test]
fn task_name_uses_the_directory_name() {
    for (task, expected) in [("/a/run", "run"), ("/", "/"), ("run", "run")] {
        assert_eq!(task_name(Path::new(task)), expected, "{task}");
    }
}

#[test]
fn split_cd_needs_a_plain_directory_and_a_command() {
    for (command, expected) in [
        ("cd /w && make", Some(("/w", "make"))),
        ("  cd /w; make", Some(("/w", "make"))),
        ("cd /w ;make", Some(("/w", "make"))),
        ("cd /w\nmake", Some(("/w", "make"))),
        ("cd /w", None),
        ("cd /w && ", None),
        ("cd /w || make", None),
        ("cd ;make", None),
        ("cd \"/a\" && make", None),
        ("cd \"/a b\" && make", None),
        ("cd && make", None),
        ("cdx /w && make", None),
        ("make", None),
    ] {
        assert_eq!(split_cd(command), expected, "{command:?}");
    }
}

#[test]
fn keep_error_keeps_the_first_line_and_the_end() {
    let short = "e".repeat(ERROR_CHARS);
    assert_eq!(keep_error(&format!(" {short}\n")), short);
    let long = format!("Exit code 1\n{}\nlast", "x".repeat(ERROR_CHARS));
    let kept = keep_error(&long);
    let tail: String = long
        .chars()
        .skip(long.chars().count() - ERROR_CHARS)
        .collect();
    assert_eq!(kept, format!("Exit code 1\n…\n{tail}"));
}

#[test]
fn error_headline_shows_the_exit_code_and_last_line() {
    let long = "x".repeat(LINE_CHARS + 1);
    for (error, expected) in [
        (
            "Exit code 2\nsource\n\nsed: bad\n",
            "exit 2: sed: bad".to_owned(),
        ),
        ("Exit code 2", "exit 2".to_owned()),
        (
            "Agent failed: limit\ndetails",
            "Agent failed: limit".to_owned(),
        ),
        ("", String::new()),
        (long.as_str(), "x".repeat(LINE_CHARS)),
    ] {
        assert_eq!(error_headline(error), expected, "{error:?}");
    }
}

#[test]
fn format_wait_rounds_down_to_the_largest_units() {
    let now: u64 = 1000;
    for (wait, expected) in [
        (-1, "now"),
        (0, "now"),
        (1, "in 1 s"),
        (59, "in 59 s"),
        (60, "in 1 min"),
        (3599, "in 59 min"),
        (3600, "in 1 h 0 min"),
        (86_399, "in 23 h 59 min"),
        (86_400, "in 1 d 0 h"),
        (90_061, "in 1 d 1 h"),
    ] {
        let time = now.checked_add_signed(wait).unwrap();
        assert_eq!(format_wait(time, now), expected, "wait {wait}");
    }
}

#[test]
fn format_age_treats_future_times_as_now() {
    for (time, expected) in [(940, "1 min ago"), (1000, "0 s ago"), (1001, "0 s ago")] {
        assert_eq!(format_age(time, 1000), expected, "time {time}");
    }
}

#[test]
fn sample_measures_the_process_that_runs_the_disk() {
    let disk = tempfile::NamedTempFile::new().unwrap();
    disk.as_file().write_all(&[1; 8192]).unwrap();
    disk.as_file().sync_all().unwrap();
    let drive = format!("file={},format=raw", disk.path().display());
    let mut vm = std::process::Command::new("/bin/sh")
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .args(["-c", "printf x; read -r line", &drive])
        .spawn()
        .unwrap();
    vm.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
    let mut monitor = VmMonitor::default();
    let first = monitor.sample(disk.path(), Some(1), 100);
    let second = monitor.sample(disk.path(), Some(1), 100);
    vm.kill().unwrap();
    vm.wait().unwrap();
    assert_eq!(monitor.pid, Some(vm.id()));
    assert!(first.cpu.is_none());
    assert!(second.cpu.is_some());
    assert!(second.memory.is_some_and(|bytes| bytes > 0));
    assert!(second.disk.is_some_and(|bytes| bytes >= 8192));
}

#[test]
fn sample_forgets_a_process_that_exited_but_keeps_the_disk_history() {
    let disk = tempfile::NamedTempFile::new().unwrap();
    let mut monitor = VmMonitor {
        pid: Some(u32::MAX),
        last_cpu: Some((5, Instant::now())),
        cpu: Some(0.5),
        disk_history: VecDeque::from([(100, 0)]),
    };
    let usage = monitor.sample(disk.path(), Some(1), 100 + DISK_SAMPLE_SECONDS);
    assert_eq!(
        (monitor.pid, monitor.cpu, usage.cpu, usage.memory),
        (None, None, None, None)
    );
    assert!(usage.disk.is_some());
    assert_eq!(usage.disk_growth, Some((0, DISK_SAMPLE_SECONDS)));
}

#[test]
fn record_disk_reports_growth_over_the_kept_span() {
    let mut monitor = VmMonitor::default();
    let start = 1000;
    let steps = [
        (start, 10, None),
        (start + DISK_SAMPLE_SECONDS - 1, 15, None),
        (
            start + DISK_SAMPLE_SECONDS,
            20,
            Some((10, DISK_SAMPLE_SECONDS)),
        ),
        (
            start + DISK_TREND_SECONDS,
            40,
            Some((30, DISK_TREND_SECONDS)),
        ),
        (
            start + DISK_TREND_SECONDS + 1,
            40,
            Some((20, DISK_TREND_SECONDS + 1 - DISK_SAMPLE_SECONDS)),
        ),
        (start + 3 * DISK_TREND_SECONDS, 50, None),
    ];
    for (now, bytes, expected) in steps {
        assert_eq!(monitor.record_disk(bytes, now), expected, "at {now}");
    }
    let times: Vec<_> = monitor.disk_history.iter().map(|(time, _)| *time).collect();
    assert_eq!(times, [start + 3 * DISK_TREND_SECONDS]);
}

#[test]
fn cmdline_uses_disk_requires_the_whole_drive_path() {
    let disk = Path::new("/state/disk.ext4");
    for (cmdline, expected) in [
        (
            b"qemu\0-drive\0file=/state/disk.ext4,format=raw\0".as_slice(),
            true,
        ),
        (b"qemu\0file=/state/disk.ext4", true),
        (b"qemu\0file=/state/disk.ext4x,format=raw", false),
        (b"qemu\0-kernel\0/state/disk.ext4", false),
        (b"qemu\0xfile=/state/disk.ext4", false),
        (b"", false),
    ] {
        assert_eq!(cmdline_uses_disk(cmdline, disk), expected, "{cmdline:?}");
    }
}

#[test]
fn cpu_ticks_counts_fields_after_the_process_name() {
    let tail = "S 1 2 3 4 5 6 7 8 9 10 250 50 0 0";
    for (stat, expected) in [
        (format!("42 (qemu) {tail}"), Some(300)),
        (format!("42 (a) (b c) {tail}"), Some(300)),
        ("42 (qemu) S 1 2 3 4 5 6 7 8 9 10 250".to_owned(), None),
        ("42 (qemu) S 1 2 3 4 5 6 7 8 9 10 x 50".to_owned(), None),
        ("no name".to_owned(), None),
    ] {
        assert_eq!(cpu_ticks(&stat), expected, "{stat}");
    }
}

#[test]
fn resident_bytes_reads_vmrss() {
    for (status, expected) in [
        ("Name:\tqemu\nVmRSS:\t  2048 kB\n", Some(2_097_152)),
        ("VmRSS:\t2048 MB\n", None),
        ("VmRSS:\tlots kB\n", None),
        ("Name:\tqemu\n", None),
    ] {
        assert_eq!(resident_bytes(status), expected, "{status:?}");
    }
}

#[test]
fn cpu_fraction_divides_by_wall_time_and_cores() {
    let second = Duration::from_secs(1);
    for (ticks, elapsed, cpus, expected) in [
        (400, second, 4, Some(1.0)),
        (100, second * 2, 4, Some(0.125)),
        (0, second, 4, Some(0.0)),
        (100, Duration::ZERO, 4, None),
        (100, second, 0, None),
        (u64::from(u32::MAX) + 1, second, 4, None),
    ] {
        assert_eq!(
            cpu_fraction(ticks, elapsed, 100, cpus),
            expected,
            "{ticks} {elapsed:?} {cpus}"
        );
    }
}

fn summarize(lines: &[String]) -> RunSummary {
    let mut summary = RunSummary::default();
    for line in lines {
        let event = LogEvent::parse(line.as_bytes()).unwrap_or_else(|| panic!("{line}"));
        summary.record_event(&event);
    }
    summary
}

fn tool_call(tool: &str, id: &str, input: &str) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"2026-12-23T11:19:04.789Z","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"{tool}","input":{input}}}]}}}}"#
    )
}

fn subagent_call(parent: &str, id: &str) -> String {
    format!(
        r#"{{"type":"assistant","parent_tool_use_id":"{parent}","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Read","input":{{}}}}]}}}}"#
    )
}

fn tool_result(id: &str, content: &str) -> String {
    format!(
        r#"{{"type":"user","timestamp":"2026-12-23T11:20:04Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","is_error":true,"content":{content}}}]}}}}"#
    )
}

fn task_started(id: &str, kind: &str, description: &str) -> String {
    format!(
        r#"{{"type":"system","subtype":"task_started","task_id":"{id}","tool_use_id":"toolu_agent","task_type":"{kind}","description":"{description}","written_at":"2026-12-23T11:19:04.789Z"}}"#
    )
}

fn task_finished(id: &str, status: &str) -> String {
    format!(
        r#"{{"type":"system","subtype":"task_notification","task_id":"{id}","status":"{status}","written_at":"2026-12-23T11:30:00Z"}}"#
    )
}

fn failed_task(id: &str, written_at: &str) -> String {
    format!(
        r#"{{"type":"system","subtype":"task_notification","task_id":"{id}","status":"failed","summary":"limit hit","written_at":"{written_at}"}}"#
    )
}

fn plan(fields: &str) -> Request {
    let separator = if fields.is_empty() { "" } else { "," };
    serde_json::from_str(&format!(
        r#"{{"sdk":"/s","image":"/i","command":[],"references":[],"host_path_references":[]{separator}{fields}}}"#
    ))
    .unwrap()
}

fn retained_run() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let task = home.path().join("run");
    let state = RunState::new(&task.join(crate::vm::STATE_DIR));
    fs::create_dir_all(state.dir()).unwrap();
    let mut request = plan("");
    request.output = Some(task.join("out"));
    request.disk = Some(task.join("disk.ext4"));
    fs::create_dir(task.join("out")).unwrap();
    runs::write_json(&state.launch_plan(), &request).unwrap();
    fs::write(state.log(), []).unwrap();
    fs::write(state.stop_marker(), []).unwrap();
    let registry = home.path().join("state/agentbox/gondolin-runs");
    fs::create_dir_all(&registry).unwrap();
    runs::write_json(&registry.join("run.json"), &task).unwrap();
    home
}

fn dashboard_page(home: &tempfile::TempDir) -> String {
    let response = dashboard_response(home);
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    response
}

// Run the listener in a private process so registry and time zone changes
// never affect concurrent tests.
fn dashboard_response(home: &tempfile::TempDir) -> String {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .env_clear()
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("TZ", "Asia/Kolkata")
        .env("AGENTBOX_TEST_PAGE", home.path().join("page"))
        .args([
            "--exact",
            "commands::dashboard::tests::serve_page_in_private_registry",
            "--ignored",
        ]);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        child.env("LLVM_PROFILE_FILE", profile);
    }
    let result = child.output().unwrap();
    assert!(result.status.success(), "{result:?}");
    fs::read_to_string(home.path().join("page")).unwrap()
}

#[test]
#[ignore = "dashboard_page runs this test with a private registry and timezone"]
fn serve_page_in_private_registry() {
    let Some(page) = std::env::var_os("AGENTBOX_TEST_PAGE") else {
        return;
    };
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| serve(&server, None));
        let response = request_page(address, "GET /", &address.to_string());
        server.unblock();
        let response = response.unwrap();
        assert!(response.contains("Content-Type: text/html; charset=utf-8\r\n"));
        fs::write(page, response).unwrap();
    });
}

/// Send one request, returning socket errors or a read timeout.
fn request_page(address: std::net::SocketAddr, route: &str, host: &str) -> io::Result<String> {
    const RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(RESPONSE_TIMEOUT))?;
    write!(
        stream,
        "{route} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}
