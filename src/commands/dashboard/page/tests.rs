//! Check page data independently of markup, then pin the three page layouts.

use super::super::monitor::DiskGrowth;
use super::super::summary::{LINE_CHARS, Quota, Subagent, Turn};
use super::super::tests::*;
use super::*;
use jiff::tz::TimeZone;

const SPECIAL: &str = "<&'\"";

#[test]
fn page_titles() {
    let clock = clock(100);
    let task = |phase| {
        Task::new(
            Path::new("/tasks/scan"),
            None,
            Ok(run(phase, None, 100)),
            &clock,
        )
    };
    let bad = Task::new(Path::new("/bad"), None, Err("error".into()), &clock);
    for (tasks, title) in [
        (vec![], "Agentbox"),
        (vec![task(Phase::Running)], "scan · Running"),
        (vec![bad], "Agentbox · 0 running"),
        (
            vec![
                task(Phase::Running),
                task(Phase::Done),
                task(Phase::Running),
            ],
            "Agentbox · 2 running",
        ),
    ] {
        assert_eq!(Page::new(tasks, &clock).title, title);
    }
}

#[test]
fn task_header_tracks_last_output() {
    let summary = RunSummary {
        last_output: Some(95),
        ..Default::default()
    };
    for (phase, live) in [(Phase::Running, true), (Phase::LoginRequired, false)] {
        let task = Task::new(
            Path::new("/tasks/a<b>"),
            Some(&summary),
            Ok(run(phase, None, 100)),
            &clock(100),
        );
        assert_eq!(task.name, "a<b>", "{phase}");
        assert_eq!(task.last_output.as_deref(), Some("5 s ago"), "{phase}");
        assert_eq!(task.running(), live, "{phase}");
    }
}

#[test]
fn run_activity_uses_the_latest_tool() {
    let summary = summarize(&[tool_call("Read", "toolu_1", r#"{"file_path":"/a"}"#)]);
    assert_eq!(
        run(Phase::Running, Some(&summary), 100).headline,
        "Reading a file"
    );
}

#[test]
fn activity_detail_names_only_the_fullest_active_quota_while_waiting() {
    for (phase, reset, limit) in [
        ("waiting_for_limit", 901, " · 5-hour limit 100% used"),
        ("waiting_for_limit", 900, " · Weekly limit 40% used"),
        ("retry", 901, ""),
    ] {
        let summary = summarize(&[
            format!(
                r#"{{"type":"rate_limit_event","rate_limit_info":{{"unifiedWindows":{{"five_hour":{{"utilization":1.0,"resetsAt":{reset}}},"seven_day":{{"utilization":0.4,"resetsAt":9000}}}}}}}}"#
            ),
            format!(r#"{{"agentbox":"{phase}","until":4500}}"#),
        ]);
        assert_eq!(
            activity_detail(&summary, &clock(900)),
            format!(" · next turn at 1:15 AM (in 1 h 0 min){limit}"),
            "{phase} {reset}"
        );
    }
}

#[test]
fn run_retry_shows_the_last_failure() {
    for (phase, shown) in [("retry", true), ("waiting_for_limit", false)] {
        let summary = summarize(&[
            r#"{"type":"result","is_error":true,"result":"API Error: 502\ndns lookup failed"}"#
                .into(),
            format!(r#"{{"agentbox":"{phase}","until":960}}"#),
        ]);
        let data = run(Phase::Running, Some(&summary), 900);
        assert_eq!(data.problems.len(), usize::from(shown), "{phase}");
        if shown {
            let (label, error) = &data.problems[0];
            assert_eq!(*label, "Last turn failed");
            assert_eq!(error.headline, "API Error: 502");
            assert_eq!(
                error.full.as_deref(),
                Some("API Error: 502\ndns lookup failed")
            );
        }
    }
}

#[test]
fn run_last_turn_alert_starts_at_the_limit() {
    for (number, shown) in [
        (None, false),
        (Some(7), false),
        (Some(8), true),
        (Some(9), true),
    ] {
        let summary = RunSummary {
            turn: number.map(|number| Turn { number, limit: 8 }),
            ..Default::default()
        };
        assert_eq!(
            run(Phase::Running, Some(&summary), 0).last_turn,
            shown,
            "{number:?}"
        );
        assert!(
            !run(Phase::Stopped, Some(&summary), 0).last_turn,
            "{number:?}"
        );
    }
}

#[test]
fn run_failed_subagents_only_in_this_session() {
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

    let data = run(Phase::Running, Some(&summary), WRITTEN + 716);
    assert_eq!(data.failures.len(), 1);
    let (name, error) = &data.failures[0];
    assert_eq!(name, "Unit 02 hunter · ended 1 min ago");
    assert_eq!(error.headline, "limit hit");
}

#[test]
fn failure_includes_unknown_and_equal_times() {
    for (when, start, expected) in [
        ("2026-12-23T11:19:03Z", Some(WRITTEN), None),
        (
            "2026-12-23T11:19:04Z",
            Some(WRITTEN),
            Some("subagent · ended 0 s ago"),
        ),
        (
            "2026-12-23T11:19:03Z",
            None,
            Some("subagent · ended 1 s ago"),
        ),
        ("", Some(WRITTEN), Some("subagent")),
    ] {
        let summary = summarize(&[
            r#"{"type":"system","subtype":"task_started","task_id":"a","task_type":"local_agent"}"#
                .into(),
            failed_task("a", when),
        ]);
        let failed = failure(&summary.tasks[0], start, &clock(WRITTEN));
        assert_eq!(
            failed.as_ref().map(|(name, _)| name.as_str()),
            expected,
            "{when} {start:?}"
        );
    }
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
        let tiles = run_tiles(Some(&summary), Some(&progress), running, &clock(7300));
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
    let tiles = run_tiles(Some(&summary), Some(&progress), true, &clock(7300));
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
    let tiles = run_tiles(None, Some(&progress), true, &clock(100));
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
fn run_work_groups_unfinished_and_reverses_finished_tasks() {
    let summary = summarize(&[
        task_started("a", "local_agent", "Unit 02 hunter"),
        task_started("b", "local_bash", "docker build"),
        task_started("c", "local_agent", "Unit 03 hunter"),
        task_started("d", "local_bash", "ls"),
        task_finished("d", "completed"),
        task_finished("a", "completed"),
        r#"{"type":"system","subtype":"task_notification","task_id":"b","status":"failed","summary":"Exit code 1\nno space","written_at":"2026-12-23T11:30:00Z"}"#.into(),
    ]);

    let data = run(Phase::Running, Some(&summary), WRITTEN + 716);
    assert_eq!(data.unfinished.len(), 1);
    let current = &data.unfinished[0];
    assert!(current.subagent);
    assert_eq!(current.name.as_deref(), Some("Unit 03 hunter"));
    assert_eq!(current.time, "11 min");
    assert_eq!(data.failed, "1 failed");
    let rows = &data.finished;
    assert_eq!(rows.len(), 3);
    assert!(!rows[0].subagent);
    assert_eq!(rows[0].command.as_ref().unwrap().headline, "ls");
    assert_eq!(rows[0].result, "ok");
    assert_eq!(rows[1].command.as_ref().unwrap().headline, "docker build");
    assert_eq!(rows[1].result, "error");
    assert_eq!(rows[1].time, "10 min");
    assert_eq!(rows[1].ended, "1 min ago");
    assert_eq!(rows[1].error.as_ref().unwrap().headline, "exit 1: no space");
    assert_eq!(rows[2].name.as_deref(), Some("Unit 02 hunter"));
}

#[test]
fn run_counts_failures_without_details() {
    for (status, count, class) in [
        ("failed", "1 failed", "error"),
        ("stopped", "none failed", "dim"),
        ("completed", "none failed", "ok"),
    ] {
        let summary = summarize(&[
            task_started("a", "local_agent", "review"),
            task_finished("a", status),
        ]);
        let data = run(Phase::Running, Some(&summary), 0);
        assert_eq!(data.failed, count, "{status}");
        assert_eq!(data.finished[0].result, class, "{status}");
        assert!(data.finished[0].error.is_none(), "{status}");
        assert!(data.failures.is_empty(), "{status}");
    }
}

#[test]
fn work_omits_missing_description_and_start_time() {
    let summary = summarize(&[
        r#"{"type":"system","subtype":"task_started","task_id":"a","task_type":"local_agent"}"#
            .into(),
    ]);
    let row = Work::new(&summary.tasks[0], Some("m"), true, &clock(WRITTEN));
    assert!(row.name.is_none() && row.model.is_none() && row.command.is_none());
    assert_eq!(row.time, "");
}

#[test]
fn work_shows_elapsed_or_start_time_for_unfinished_tasks() {
    let summary = summarize(&[
        task_started("a", "local_agent", "hunt <1>"),
        task_started("b", "local_bash", "cd /w && ls"),
    ]);
    for (running, time) in [(true, "1 h 0 min"), (false, "started 1 h 0 min ago")] {
        let clock = clock(WRITTEN + 3600);
        let row = Work::new(&summary.tasks[0], Some("m"), running, &clock);
        assert_eq!(row.time, time, "{running}");
        assert_eq!(row.name.as_deref(), Some("hunt <1>"));
        assert_eq!(row.model.as_deref(), Some("m"));
        let row = Work::new(&summary.tasks[1], Some("m"), running, &clock);
        assert!(row.model.is_none());
        let command = row.command.unwrap();
        assert_eq!(command.headline, "ls");
        assert_eq!(command.note.as_deref(), Some("in /w"));
    }
}

#[test]
fn run_recent_tool_keeps_its_error() {
    let summary = summarize(&[
        tool_call("Bash", "one", r#"{"command":"grep <a> & <b>"}"#),
        tool_result("one", r#""bad <c>""#),
    ]);
    let data = run(Phase::Running, Some(&summary), WRITTEN + 120);
    let call = &data.tools[0];
    assert_eq!(data.latest, " · latest 2 min ago");
    assert_eq!(call.age, "2 min ago");
    assert_eq!(call.agent, "lead");
    assert!(call.tool.is_none());
    assert_eq!(call.command.as_ref().unwrap().headline, "grep <a> & <b>");
    assert_eq!(call.error.as_ref().unwrap().headline, "bad <c>");
}

#[test]
fn action_labels_old_and_failed_calls() {
    for (failed, age, class) in [
        (false, STALE_SECONDS, ""),
        (true, STALE_SECONDS, "failed"),
        (false, STALE_SECONDS + 1, "old"),
        (true, STALE_SECONDS + 1, "failed old"),
    ] {
        let call = ToolCall {
            agent: "Unit 02 hunter".into(),
            tool: "Read".into(),
            id: None,
            command: Some("/a.go".into()),
            at: Some(0),
            error: failed.then(|| "failed".into()),
        };
        let row = Action::new(&call, 2, &clock(age));
        assert_eq!(row.class, class, "{failed} {age}");
        assert_eq!(row.tool.as_deref(), Some("Read"));
        assert_eq!(row.age, "10 min ago");
        assert_eq!(row.count, 2);
    }
}

#[test]
fn run_empty_summary_omits_work_and_quotas() {
    let data = run(Phase::Running, Some(&RunSummary::default()), 100);
    assert!(
        data.unfinished.is_empty()
            && data.finished.is_empty()
            && data.tools.is_empty()
            && data.quotas.is_empty()
    );
}

#[test]
fn run_quotas_show_usage_until_reset() {
    let summary = summarize(&[
        r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.99,"resetsAt":3600}}}}"#.into(),
    ]);
    for (now, value, class, note) in [
        (3599, Some("99%"), "full", "resets 1:00 AM · in 1 s"),
        (
            3600,
            None,
            "",
            "reset at 1:00 AM · waiting for a new report",
        ),
    ] {
        let data = run(Phase::Running, Some(&summary), now);
        let meter = &data.quotas[0];
        assert_eq!(
            (
                meter.name.as_str(),
                meter.value.as_deref(),
                meter.class,
                meter.note.as_str()
            ),
            ("5-hour limit", value, class, note),
            "{now}"
        );
    }
}

#[test]
fn run_quotas_show_usage_without_a_reset_time() {
    let summary = summarize(&[
        r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.8}}}}"#.into(),
    ]);
    let data = run(Phase::Running, Some(&summary), WRITTEN);
    assert_eq!(data.quotas[0].value.as_deref(), Some("80%"));
    assert_eq!(data.quotas[0].note, "");
}

#[test]
fn settings_distinguish_checkout_copy_and_no_source() {
    for (fields, expected) in [
        (r#""checkout":"/src/lnd""#, Some("")),
        (r#""source":"/src/lnd""#, Some("copied from ")),
        ("", None),
    ] {
        let data = Settings::new(&plan(fields), None);
        assert_eq!(
            data.project,
            expected.map(|prefix| (prefix, "/src/lnd".into())),
            "{fields}"
        );
        assert!(data.lead.is_none() && data.models.is_empty() && data.effort.is_none());
    }
}

#[test]
fn settings_prefer_logged_models_and_group_subagents() {
    let plan = plan(
        r#""background":{"stop_marker":"/s","control":"/c","model":"opus","effort":"high","nested_kvm":false,"kernel_args":[]}"#,
    );
    let settings = Settings::new(&plan, None);
    assert_eq!(settings.lead.as_deref(), Some("opus"));
    assert_eq!(settings.effort.as_deref(), Some("high"));
    let mut summary = RunSummary {
        lead_model: Some("m".into()),
        ..Default::default()
    };
    for (id, model) in ["t", "s<1>", "s<1>"].iter().enumerate() {
        summary.subagents.insert(
            id.to_string(),
            Subagent {
                name: None,
                model: Some((*model).into()),
            },
        );
    }
    let settings = Settings::new(&plan, Some(&summary));
    assert_eq!(settings.lead.as_deref(), Some("m"));
    assert_eq!(
        settings.models.into_iter().collect::<Vec<_>>(),
        ["s<1>", "t"]
    );
    summary.lead_model = Some(String::new());
    assert!(Settings::new(&plan, Some(&summary)).lead.is_none());
}

#[test]
fn timeline_keeps_three_latest_lines_and_separates_times() {
    let timeline = Timeline::new("1\n2\n1970-01-01T01:00:00Z run <3>\n4", &clock(7200));
    assert_eq!(timeline.earlier, [(String::new(), "1".into())]);
    assert_eq!(timeline.caption, "Show 1 earlier entry");
    assert_eq!(
        timeline.latest,
        [
            (String::new(), "2".into()),
            ("1:00 AM".into(), "run <3>".into()),
            (String::new(), "4".into())
        ]
    );
    assert_eq!(Timeline::new("1\n2\n3", &clock(0)).earlier, Vec::new());
    assert_eq!(
        Timeline::new("1\n2\n3\n4\n5", &clock(0)).caption,
        "Show 2 earlier entries"
    );
}

#[test]
fn text_expands_only_when_the_headline_omits_content() {
    for (command, headline, full, note) in [
        (" ls -la \n", "ls -la", None, None),
        ("cd /w && make", "make", None, Some("in /w")),
        ("cd /x\nmake <all>", "make <all>", None, Some("in /x")),
        (
            "cd /w && make\ninstall",
            "make",
            Some("make\ninstall"),
            Some("in /w"),
        ),
        ("first\nsecond", "first", Some("first\nsecond"), None),
    ] {
        let data = Text::command(command);
        assert_eq!(
            (
                data.headline.as_str(),
                data.full.as_deref(),
                data.note.as_deref()
            ),
            (headline, full, note),
            "{command:?}"
        );
    }
    let long = "x".repeat(LINE_CHARS + 1);
    let data = Text::command(&long);
    assert_eq!(data.headline, "x".repeat(LINE_CHARS));
    assert_eq!(data.full, Some(long));
}

#[test]
fn vm_meters_show_usage_and_limits() {
    let plan = plan(r#""memory_gib":8,"disk_gib":40,"cpus":4"#);
    let usage = VmUse {
        cpu: Some(2.0),
        memory: Some(2 * 1_073_741_824),
        disk: Some(36 * 1_073_741_824),
        disk_growth: Some(DiskGrowth {
            bytes: 1_610_612_736,
            seconds: 3600,
        }),
    };

    let meters = vm_meters(&usage, &plan);
    let shown: Vec<_> = meters
        .iter()
        .map(|m| {
            (
                m.name.as_str(),
                m.value.as_deref(),
                m.class,
                m.note.as_str(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("CPU", Some("50%"), "", "of 4 vCPUs"),
            (
                "Memory",
                Some("25%"),
                "plain",
                "2.0 GiB of 8 GiB · includes the guest's file cache"
            ),
            (
                "Disk image",
                Some("90%"),
                "full",
                "36.0 GiB of 40 GiB · grew 1.5 GiB in the last 1 h 0 min · never shrinks, so the guest may have more free space"
            )
        ]
    );
}

#[test]
fn vm_meters_use_two_vcpus_by_default() {
    let usage = VmUse {
        cpu: Some(1.0),
        ..VmUse::default()
    };
    let meters = vm_meters(&usage, &plan(""));
    assert_eq!(meters[0].value.as_deref(), Some("50%"));
    assert_eq!(meters[0].note, "of 2 vCPUs");
}

#[test]
fn vm_meters_call_growth_below_a_tenth_of_a_gib_unchanged() {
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

        let meters = vm_meters(&usage, &plan(""));
        assert_eq!(
            meters[2].note,
            format!("0.0 GiB{expected}never shrinks, so the guest may have more free space"),
            "{grown}"
        );
    }
}

#[test]
fn vm_meters_show_partial_samples() {
    let usage = VmUse {
        disk: Some(1 << 30),
        ..Default::default()
    };
    let meters = vm_meters(&usage, &plan(""));
    assert!(meters.iter().all(|m| m.value.is_none()));
    assert_eq!(meters[0].note, "of 2 vCPUs");
    assert_eq!(meters[1].note, "includes the guest's file cache");
    assert_eq!(
        meters[2].note,
        "1.0 GiB · never shrinks, so the guest may have more free space"
    );
    let usage = VmUse {
        memory: Some(1 << 30),
        ..Default::default()
    };
    assert_eq!(
        vm_meters(&usage, &plan(r#""cpus":4"#))[0].note,
        "measuring… · of 4 vCPUs"
    );
}

#[test]
fn meter_clamps_percentage() {
    for (used, expected) in [(-0.2, "0%"), (0.355, "36%"), (1.7, "100%")] {
        let meter = Meter::new("<n>".into(), Some(used), "", "&".into());
        assert_eq!(meter.value.as_deref(), Some(expected), "{used}");
    }
}

#[test]
fn page_unreadable_task_still_shows_the_header() {
    let clock = clock(0);
    let task = Task::new(Path::new("/scan"), None, Err(SPECIAL.into()), &clock);
    let html = Page::new(vec![task], &clock).render().unwrap();
    assert!(html.contains("<h2>scan</h2>"));
    assert!(html.contains("<pre>&#60;&#38;&#39;&#34;</pre>"));
    assert!(!html.contains("<span class=\"phase "));
    assert!(!html.contains("<p class=state>"));
}

#[test]
fn page_omits_missing_progress_and_command_text() {
    let clock = clock(WRITTEN);
    let summary = summarize(&[
        task_started("a", "local_bash", "make"),
        tool_call("Read", "one", "{}"),
    ]);
    let data = run(Phase::Running, Some(&summary), clock.now);
    let task = Task::new(Path::new("/scan"), Some(&summary), Ok(data), &clock);
    let html = Page::new(vec![task], &clock).render().unwrap();
    assert!(!html.contains("<h3>Progress</h3>"));
    assert!(html.contains("<td><code>make</code></td>"));
    assert!(html.contains("<td><span class=tool>Read</span></td>"));
}

#[test]
fn page_lists_models_when_only_one_role_is_known() {
    let clock = clock(0);
    for (lead, expected) in [(true, "lead"), (false, "subagents")] {
        let mut settings = Settings::new(&plan(""), None);
        if lead {
            settings.lead = Some("model".into());
        } else {
            settings.models.insert("model".into());
        }
        let mut data = run(Phase::Running, None, 0);
        data.settings = Some(settings);
        let task = Task::new(Path::new("/scan"), None, Ok(data), &clock);
        let html = Page::new(vec![task], &clock).render().unwrap();
        assert!(
            html.contains(&format!(
                "<dd>{expected} <span class=chip>model</span></dd>"
            )),
            "{expected}"
        );
    }
}

#[test]
fn page_escapes_tile_meter_and_status_text() {
    let clock = clock(0);
    let mut summary = summarize(&[
        task_started("a", "local_agent", "review"),
        task_finished("a", "stopped"),
    ]);
    summary.tasks[0].finished.as_mut().unwrap().status = Some(SPECIAL.into());
    let mut data = run(Phase::Done, Some(&summary), 0);
    data.tiles.push(Tile {
        label: "Turn",
        value: SPECIAL.into(),
        note: SPECIAL.into(),
    });
    data.quotas
        .push(Meter::new(SPECIAL.into(), None, "", SPECIAL.into()));
    let task = Task::new(Path::new("/scan"), None, Ok(data), &clock);
    let html = Page::new(vec![task], &clock).render().unwrap();
    let escaped = "&#60;&#38;&#39;&#34;";
    for expected in [
        format!("<b>{escaped}</b><span class=note>{escaped}</span>"),
        format!("<span>{escaped}</span>"),
        format!("<div class=note>{escaped}</div>"),
        format!("<span class=dim>{escaped}</span>"),
    ] {
        assert!(html.contains(&expected), "{expected}");
    }
}

#[test]
fn page_snapshots() {
    let clock = clock(WRITTEN + 716);
    let running = snapshot_task(Phase::Running, &clock);
    let exited = snapshot_task(Phase::Exited, &clock);
    for (name, task, expected) in [
        (
            "running",
            running,
            include_str!("../../../../tests/fixtures/running.html"),
        ),
        (
            "exited",
            exited,
            include_str!("../../../../tests/fixtures/exited.html"),
        ),
        (
            "retry",
            retry_task(&clock),
            include_str!("../../../../tests/fixtures/retry.html"),
        ),
    ] {
        let html = Page::new(vec![task], &clock)
            .render()
            .unwrap()
            .replace(
                include_str!("../../../../templates/page.css").trim_end(),
                "page.css",
            )
            .replace(
                include_str!("../../../../templates/page.js").trim_end(),
                "page.js",
            );
        assert_eq!(html, expected, "{name}");
    }
}

fn retry_task(clock: &Clock) -> Task {
    let path = Path::new("/tasks/scan");
    let summary = RunSummary {
        activity: Activity::Supervisor(SupervisorEvent::Retry {
            until: clock.now + 300,
        }),
        ..Default::default()
    };
    let progress = Progress {
        text: "2026-12-23T11:30:00Z Checked the first file".into(),
        modified: None,
    };
    let mut run = Run::new(
        path,
        Phase::Running,
        None,
        Some(&summary),
        Some(&progress),
        clock,
    );
    run.settings = Some(Settings::new(&plan(""), Some(&summary)));
    Task::new(path, Some(&summary), Ok(run), clock)
}

fn clock(now: u64) -> Clock {
    Clock {
        now,
        zone: TimeZone::UTC,
    }
}

fn run(phase: Phase, summary: Option<&RunSummary>, now: u64) -> Run {
    Run::new(Path::new("/task"), phase, None, summary, None, &clock(now))
}

fn snapshot_task(phase: Phase, clock: &Clock) -> Task {
    let mut summary = summarize(&[
        task_started("one", "local_agent", "a"),
        task_started("two", "local_bash", "b"),
        task_started("three", "local_agent", "c"),
        failed_task("three", "2026-12-23T11:30:00Z"),
        task_started("four", "local_bash", "d"),
        task_finished("four", "completed"),
    ]);
    for task in &mut summary.tasks {
        task.description = Some(format!("cd /{SPECIAL} && build {SPECIAL}\nline {SPECIAL}"));
        task.progress = Some(SPECIAL.into());
    }
    summary.tasks[2].finished.as_mut().unwrap().failure = Some(format!("{SPECIAL}\n{SPECIAL}"));
    summary.subagents.insert(
        "toolu_agent".into(),
        Subagent {
            name: Some(SPECIAL.into()),
            model: Some(SPECIAL.into()),
        },
    );
    summary.subagents.insert(
        "other".into(),
        Subagent {
            name: None,
            model: Some(format!("z{SPECIAL}")),
        },
    );
    summary.lead_model = Some(SPECIAL.into());
    summary.turn = Some(Turn {
        number: 2,
        limit: 2,
    });
    summary.run_started = Some(WRITTEN - 100);
    summary.turn_started = Some(WRITTEN);
    summary.last_output = Some(WRITTEN + 700);
    summary.activity = Activity::Tool(SPECIAL.into());
    summary.turn_error = Some(format!("{SPECIAL}\n{SPECIAL}"));
    summary.sandbox_message = Some(format!("{SPECIAL}\n{SPECIAL}"));
    for (name, used) in [(SPECIAL, Some(0.8)), ("five_hour", None)] {
        summary.quotas.insert(
            name.into(),
            Quota {
                used,
                reset: Some(clock.now + 500),
            },
        );
    }
    for tool in ["Bash", SPECIAL, SPECIAL] {
        summary.recent_tools.push_back(ToolCall {
            agent: SPECIAL.into(),
            tool: tool.into(),
            id: None,
            command: Some(format!("cd /w<& && make {SPECIAL}")),
            at: Some(WRITTEN),
            error: (tool == "Bash").then(|| format!("Exit code 2\n{SPECIAL}")),
        });
    }
    let path = Path::new("/tasks").join(SPECIAL);
    let progress = Progress {
        text: [SPECIAL; 5].join("\n"),
        modified: Some(WRITTEN + 600),
    };
    let mut run = Run::new(
        &path,
        phase,
        Some(3),
        Some(&summary),
        Some(&progress),
        clock,
    );
    let mut plan = plan(
        r#""background":{"stop_marker":"/s","control":"/c","nested_kvm":false,"kernel_args":[]},"disk_gib":8"#,
    );
    plan.source = Some(SPECIAL.into());
    plan.background.as_mut().unwrap().effort = Some(SPECIAL.into());
    run.settings = Some(Settings::new(&plan, Some(&summary)));
    run.blocker = Some(SPECIAL.into());
    if run.running {
        run.vm = vm_meters(
            &VmUse {
                cpu: Some(0.4),
                disk: Some(4 << 30),
                ..Default::default()
            },
            &plan,
        );
    }
    Task::new(&path, Some(&summary), Ok(run), clock)
}
