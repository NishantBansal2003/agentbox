//! Verify dashboard markup, escaping and formatting.

use super::super::monitor::DiskGrowth;
use super::super::summary::{Subagent, Turn};
use super::super::tests::*;
use super::*;

#[test]
fn page_title_names_a_single_task_or_counts_running_ones() {
    let task = PathBuf::from("/tasks/scan");
    let running = Some(Phase::Running);
    for (tasks, phases, expected) in [
        (vec![], vec![], "Agentbox"),
        (vec![task.clone()], vec![running], "scan · Running"),
        (vec![task.clone()], vec![None], "Agentbox · 0 running"),
        (
            vec![task.clone(), task.clone(), task],
            vec![running, Some(Phase::Done), running],
            "Agentbox · 2 running",
        ),
    ] {
        assert_eq!(page_title(&tasks, &phases), expected, "{phases:?}");
    }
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
    for (turn, shown) in [
        (
            Some(Turn {
                number: 7,
                limit: 8,
            }),
            false,
        ),
        (
            Some(Turn {
                number: 8,
                limit: 8,
            }),
            true,
        ),
        (None, false),
    ] {
        let summary = RunSummary {
            turn,
            ..RunSummary::default()
        };
        let mut html = String::new();
        summary.render_last_turn_alert(&mut html);
        assert_eq!(
            html.contains("<b>This is the last allowed turn.</b>"),
            shown,
            "{turn:?}"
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
            turn: Some(Turn {
                number: 2,
                limit: 8,
            }),
            turn_started: Some(3700),
            activity: retry_at.map_or(Activity::Starting, |until| {
                Activity::Supervisor(SupervisorEvent::Retry { until })
            }),
            ..RunSummary::default()
        };
        let progress = Progress {
            text: "done".into(),
            modified: Some(7000),
        };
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
    let progress = Progress {
        text: "done".into(),
        modified: Some(7000),
    };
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
    let progress = Progress {
        text: "done".into(),
        modified: None,
    };
    let tiles = run_tiles(None, Some(&progress), true, 100, &TimeZone::UTC);
    assert!(tiles.is_empty());
}

#[test]
fn turn_tile_counts_the_turns_left() {
    for (turn, limit, value, note) in [
        (6, 8, "6 of 8", "2 more allowed"),
        (7, 8, "7 of 8", "1 more allowed"),
        (8, 8, "8 of 8", "the last allowed turn"),
        (9, 8, "9 of 8", "the last allowed turn"),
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
fn render_work_counts_failures_without_details() {
    let summary = summarize(&[
        task_started("a", "local_agent", "review"),
        task_finished("a", "failed"),
    ]);
    let mut html = String::new();
    summary.render_work(&mut html, WRITTEN + 716, true);
    assert!(html.contains("newest first · 1 failed</span>"));
    assert!(html.contains("<tr class=failed>"));
    assert!(!html.contains("<div class=error>"));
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
fn render_tool_call_distinguishes_old_and_failed_rows() {
    for (failed, age, row) in [
        (true, STALE_SECONDS, "<tr class=\"failed\">"),
        (false, STALE_SECONDS + 1, "<tr class=\"old\">"),
    ] {
        let call = ToolCall {
            agent: "lead".into(),
            tool: "Bash".into(),
            id: None,
            command: None,
            at: Some(0),
            error: failed.then(|| "failed".into()),
        };
        let mut html = String::new();
        render_tool_call(&mut html, &call, 1, age);
        assert!(html.starts_with(row), "{failed} {age}: {html}");
    }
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
            Some(Phase::Running),
            Some(&summary),
            "<div class=top><h2>a&lt;b&gt;</h2><span class=\"phase running\">Running</span>\
             <span class=\"live on\">Last output 5 s ago</span></div>",
        ),
        (
            Some(Phase::LoginRequired),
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
    render_settings(&mut html, Path::new("/tasks/a<b>"), &plan, None);
    assert_eq!(
        html,
        "<dl><dt>Task folder</dt><dd><code class=copy>/tasks/a&lt;b&gt;</code></dd>\
         <dt>Project</dt><dd><code>/src/lnd</code></dd><dt>Models</dt><dd>lead \
         <span class=chip>opus</span></dd><dt>Effort</dt><dd>high</dd></dl>"
    );
}

#[test]
fn render_settings_shows_a_copied_source_and_only_the_folder_without_a_project() {
    let mut html = String::new();
    render_settings(
        &mut html,
        Path::new("/t"),
        &plan(r#""source":"/src""#),
        None,
    );
    assert!(
        html.contains("<dt>Project</dt><dd>copied from <code>/src</code></dd></dl>"),
        "{html}"
    );
    let mut html = String::new();
    render_settings(&mut html, Path::new("/t"), &plan(""), None);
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
            subagents: subagent_models
                .iter()
                .enumerate()
                .map(|(call, &model)| {
                    (
                        call.to_string(),
                        Subagent {
                            name: None,
                            model: Some(model.into()),
                        },
                    )
                })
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
        disk_growth: Some(DiskGrowth {
            bytes: 1_610_612_736,
            seconds: 3600,
        }),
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
            disk_growth: Some(DiskGrowth {
                bytes: grown,
                seconds: 600,
            }),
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
        (Activity::Starting, "Starting a turn"),
        (
            Activity::Supervisor(SupervisorEvent::WaitingForLimit { until: 10 }),
            "Waiting for the usage limit to reset",
        ),
        (
            Activity::Supervisor(SupervisorEvent::Stalled { until: 20 }),
            "Paused because recent turns made no progress",
        ),
        (Activity::Responding, "Thinking and writing"),
        (Activity::Tool("Bash".into()), "Running a shell command"),
        (
            Activity::Tool("command_execution".into()),
            "Running a shell command",
        ),
        (Activity::Tool("Grep".into()), "Searching files"),
        (Activity::Tool("Skill".into()), "Using Skill"),
    ] {
        assert_eq!(describe_activity(&activity), expected, "{activity:?}");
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
