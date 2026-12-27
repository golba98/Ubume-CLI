//! Prompt runs side by side with the reference's. Each scenario starts the reference
//! application and this one in the same throwaway home, one after the other, each in its own
//! pseudo-terminal, with the same fake `codex` that a test steers with marker files, types the
//! same keys into both, and compares everything on the terminal (history and viewport, with
//! colours), the fake provider's log of arguments and standard input, and what was saved.
//!
//! These tests need the reference checkout and its runtime, so they run only when
//! `UBUME_TS_ORACLE` names it (see `differential.rs`).
#![cfg(unix)]

mod e2e_runs_support;
mod intended;

use e2e_runs_support::*;
use ubume_testkit::IsolatedEnv;

/// How many scenarios run at once: each owns two pseudo-terminals and a throwaway home, and a
/// busy machine delays the reference's frames, so only a few share the machine.
const AT_A_TIME: usize = 3;

/// A counting lock for the scenarios in progress.
struct Turns {
    running: std::sync::Mutex<usize>,
    freed: std::sync::Condvar,
}

static TURNS: Turns = Turns {
    running: std::sync::Mutex::new(0),
    freed: std::sync::Condvar::new(),
};

struct Turn;

impl Turn {
    fn wait() -> Turn {
        let mut running = TURNS.running.lock().unwrap_or_else(|p| p.into_inner());
        while *running >= AT_A_TIME {
            running = TURNS.freed.wait(running).unwrap_or_else(|p| p.into_inner());
        }
        *running += 1;
        Turn
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut running = TURNS.running.lock().unwrap_or_else(|p| p.into_inner());
        *running -= 1;
        TURNS.freed.notify_one();
    }
}

/// What one application showed and saved in a scenario.
struct Shown {
    screens: Vec<(&'static str, Whole, Vec<String>)>,
    saved: Vec<(String, String)>,
}

fn play(
    of_reference: bool,
    oracle: &std::path::Path,
    env: &IsolatedEnv,
    scenario: &Scenario,
    size: (u16, u16),
) -> Shown {
    prepare(env, scenario);
    let mut term = start(of_reference, oracle, env, scenario, scenario.args, size);
    let mut screens = record(&mut term, env, &scenario.steps);
    drop(term);
    if let Some(steps) = &scenario.resume {
        let id = saved_chat_id(env);
        let mut term = start(
            of_reference,
            oracle,
            env,
            scenario,
            &["--resume", &id],
            size,
        );
        screens.extend(record(&mut term, env, steps));
        drop(term);
    }
    Shown {
        screens,
        saved: saved_files(env),
    }
}

fn with_reference_level(tool: Tool, text: &str) -> String {
    if matches!(tool, Tool::Codex) {
        return text.to_string();
    }
    let level = ubume_testkit::reference_reasoning("");
    text.replace(
        r#""reasoningLevel": """#,
        &format!(r#""reasoningLevel": "{level}""#),
    )
}

fn run(scenario: &Scenario) {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    let _turn = Turn::wait();
    let verbose = std::env::var_os("UBUME_E2E_SHOW").is_some();
    for &size in &scenario.sizes {
        let env = IsolatedEnv::new();
        if let Some(only) = std::env::var_os("UBUME_E2E_ONLY") {
            // Exploring: one application, its screens printed, nothing compared.
            let shown = play(only == "ref", &oracle, &env, scenario, size);
            for (what, whole, calls) in &shown.screens {
                println!("== {what}\n{}", whole.text().join("\n"));
                println!("calls: {calls:#?}");
            }
            for (path, text) in &shown.saved {
                println!("## {path}\n{text}");
            }
            continue;
        }
        let [wanted, got] =
            [true, false].map(|of_reference| play(of_reference, &oracle, &env, scenario, size));
        for ((what, want, want_calls), (_, got, got_calls)) in
            wanted.screens.iter().zip(&got.screens)
        {
            let label = format!("{}: {what} at {}x{}", scenario.name, size.0, size.1);
            // The reference's footer names no level for a model whose list has none; this
            // application shows the level it sends. That one row is left out.
            let (mut want, mut got) = (want.clone(), got.clone());
            intended::footer_apart(
                &mut want.rows,
                &mut got.rows,
                "OpenAI Codex CLI / gpt-5.4  ·",
                "OpenAI Codex CLI / gpt-5.4 (High)",
            );
            let (want, got) = (&want, &got);
            if verbose {
                println!("== {label}");
                for (w, g) in want.text().iter().zip(got.text()) {
                    println!("{w:<width$}|{g}", width = usize::from(size.0));
                }
            }
            let found = differences(got, want, 12);
            assert!(
                found.is_empty(),
                "{label}: the terminals differ\n{}\n--- got\n{}\n--- want\n{}",
                found.join("\n"),
                got.text().join("\n"),
                want.text().join("\n")
            );
            assert_eq!(
                got_calls, want_calls,
                "{label}: the provider was called differently"
            );
        }
        if scenario.compare_saved {
            // Antigravity and Vibe have no level a person could pick for these models. The
            // reference records its built-in one in a run all the same.
            let saved: Vec<(String, String)> = got
                .saved
                .iter()
                .map(|(path, text)| (path.clone(), with_reference_level(scenario.tool, text)))
                .collect();
            assert_same_saved(&saved, &wanted.saved, scenario.name);
        }
    }
}

const MARKDOWN: [&str; 3] = [
    "# Title\n\nFirst ",
    "paragraph with **bold** and `code`.\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
    "\nDone.",
];

#[test]
fn a_markdown_answer_streams_and_ends_the_same() {
    run(&Scenario::new(
        "markdown",
        plan(&[answer(&[
            (MARKDOWN[0], Some("first")),
            (MARKDOWN[1], Some("second")),
            (MARKDOWN[2], None),
        ])]),
        vec![
            Step::Say("write markdown"),
            Step::At("first"),
            Step::Compare("first piece"),
            Step::Release("first"),
            Step::At("second"),
            Step::Compare("second piece"),
            Step::Release("second"),
            Step::At("end"),
            Step::Compare("answer complete, process still running"),
            Step::Release("end"),
            Step::See("Done."),
            Step::Pause(1500),
            Step::Compare("after the end"),
            Step::Exit,
        ],
    ));
}

/// A run that ends at once with the given text.
fn short_run(text: &str) -> Vec<String> {
    vec![
        thread_started(),
        turn_started(),
        message("item.started", "m1", text),
        message("item.completed", "m1", text),
        turn_completed(),
        hold("end"),
    ]
}

#[test]
fn tool_activity_and_a_file_edit_look_the_same() {
    let mut steps = vec![thread_started(), turn_started()];
    steps.push(command(
        "item.started",
        "c1",
        "echo hello",
        "in_progress",
        "",
        0,
    ));
    steps.push(hold("tool"));
    steps.push(command(
        "item.completed",
        "c1",
        "echo hello",
        "completed",
        "hello\n",
        0,
    ));
    steps.push(command("item.started", "c2", "false", "in_progress", "", 0));
    steps.push(command(
        "item.completed",
        "c2",
        "false",
        "failed",
        "nope\nsecond line\n",
        1,
    ));
    steps.push(write_file(
        "demo.ts",
        "export const result = 2;\nexport const added = true;\n",
    ));
    // No `file_change` item: only this application draws a row for one.
    steps.push(hold("edit"));
    steps.push(message("item.started", "m1", "Edited demo.ts."));
    steps.push(message("item.completed", "m1", "Edited demo.ts."));
    steps.push(turn_completed());
    steps.push(hold("end"));
    let mut scenario = Scenario::new(
        "tools",
        plan(&[steps]),
        vec![
            Step::Say("change the demo"),
            Step::At("tool"),
            Step::Compare("a command running"),
            Step::Release("tool"),
            Step::At("edit"),
            Step::Compare("commands done, file edited"),
            Step::Release("edit"),
            Step::At("end"),
            Step::Release("end"),
            Step::See("Edited demo.ts."),
            Step::Compare("after the run"),
            Step::Say("/diff"),
            Step::Compare("the diff"),
            Step::Send("\x1b"),
            Step::Exit,
        ],
    );
    scenario.files = &[("demo.ts", "export const result = 1;\n")];
    run(&scenario);
}

#[test]
fn reasoning_progress_and_a_long_answer_look_the_same() {
    let long: String = (1..=60)
        .map(|n| format!("Line number {n} of the long answer.\n"))
        .collect();
    let steps = vec![
        thread_started(),
        turn_started(),
        reasoning("item.started", "r1", "Considering the question carefully"),
        err("a note on standard error"),
        hold("thinking"),
        reasoning(
            "item.completed",
            "r1",
            "Considering the question carefully\n\nand then some more",
        ),
        message("item.started", "m1", &long[..400]),
        message("item.completed", "m1", &long),
        turn_completed(),
        hold("end"),
    ];
    run(&Scenario::new(
        "reasoning and scrolling",
        plan(&[steps]),
        vec![
            Step::Say("think and then talk a lot"),
            Step::At("thinking"),
            Step::Compare("reasoning"),
            Step::Release("thinking"),
            Step::At("end"),
            Step::Compare("a long answer, still running"),
            Step::Release("end"),
            Step::See("Line number 60"),
            Step::Compare("after the run"),
            Step::Exit,
        ],
    ));
}

#[test]
fn a_failing_provider_looks_the_same() {
    let steps = vec![
        thread_started(),
        turn_started(),
        err("boom: the provider fell over"),
        hold("fail"),
        exit(3),
    ];
    run(&Scenario::new(
        "failing provider",
        plan(&[steps]),
        vec![
            Step::Say("hello"),
            Step::At("fail"),
            Step::Release("fail"),
            Step::See("Ask again"),
            Step::Compare("after the failure"),
            Step::Exit,
        ],
    ));
}

#[test]
fn a_failed_turn_looks_the_same() {
    let steps = vec![
        thread_started(),
        turn_started(),
        reasoning("item.completed", "r1", "Looking into it"),
        out(r#"{"type":"turn.failed","error":{"message":"The model exploded."}}"#),
        hold("fail"),
        exit(1),
    ];
    run(&Scenario::new(
        "failed turn",
        plan(&[steps]),
        vec![
            Step::Say("hello"),
            Step::At("fail"),
            Step::Release("fail"),
            Step::See("Ask again"),
            Step::Compare("after the failure"),
            Step::Exit,
        ],
    ));
}

#[test]
fn an_authentication_error_looks_the_same() {
    let steps = vec![
        err("Error: not logged in. Please sign in with codex login."),
        hold("fail"),
        exit(1),
    ];
    run(&Scenario::new(
        "authentication error",
        plan(&[steps]),
        vec![
            Step::Say("hello"),
            Step::At("fail"),
            Step::Release("fail"),
            Step::See("Ask again"),
            Step::Compare("after the failure"),
            Step::Exit,
        ],
    ));
}

#[test]
fn a_missing_executable_looks_the_same() {
    let mut scenario = Scenario::new(
        "missing executable",
        plan(&[short_run("never")]),
        vec![
            Step::Say("hello"),
            Step::See("Ask again"),
            Step::Compare("after the failure"),
            Step::Exit,
        ],
    );
    scenario.missing_executable = true;
    run(&scenario);
}

#[test]
fn ctrl_c_stops_a_run_and_a_new_prompt_follows() {
    let first = vec![
        thread_started(),
        turn_started(),
        message("item.started", "m1", "Partial answer"),
        hold("running"),
        hang(),
    ];
    let mut steps = short_run("Second answer.");
    steps.pop();
    steps.push(hold("end2"));
    run(&Scenario::new(
        "ctrl+c",
        plan(&[first, steps]),
        vec![
            Step::Say("first prompt"),
            Step::At("running"),
            Step::Compare("running"),
            Step::CtrlC,
            Step::Compare("after ctrl+c"),
            Step::Say("second prompt"),
            Step::At("end2"),
            Step::Release("end2"),
            Step::See("Second answer."),
            Step::Compare("second answer"),
            Step::Exit,
        ],
    ));
}

#[test]
fn a_queued_prompt_runs_after_the_first_the_same() {
    let first = answer(&[("First answer.", Some("running"))]);
    let first: Vec<String> = first
        .into_iter()
        .map(|s| s.replace(r#""end""#, r#""end1""#))
        .collect();
    let mut second = short_run("Second answer.");
    second.pop();
    second.push(hold("end2"));
    run(&Scenario::new(
        "queued prompt",
        plan(&[first, second]),
        vec![
            Step::Say("first prompt"),
            Step::At("running"),
            Step::Say("second prompt"),
            Step::Compare("a prompt queued"),
            Step::Release("running"),
            Step::At("end1"),
            Step::Release("end1"),
            Step::At("end2"),
            Step::Compare("the queued prompt runs"),
            Step::Release("end2"),
            Step::See("Second answer."),
            Step::Compare("both answered"),
            Step::Exit,
        ],
    ));
}

#[test]
fn send_now_interrupts_the_run_the_same() {
    let first = vec![
        thread_started(),
        turn_started(),
        message("item.started", "m1", "Partial answer"),
        hold("running"),
        hang(),
    ];
    let mut second = short_run("Second answer.");
    second.pop();
    second.push(hold("end2"));
    run(&Scenario::new(
        "send now",
        plan(&[first, second]),
        vec![
            Step::Say("first prompt"),
            Step::At("running"),
            Step::Say("second prompt"),
            Step::Compare("a prompt queued"),
            Step::Say("/send-now"),
            Step::At("end2"),
            Step::Compare("sent now"),
            Step::Release("end2"),
            Step::See("Second answer."),
            Step::Compare("after"),
            Step::Exit,
        ],
    ));
}

#[test]
fn a_shell_command_looks_the_same() {
    run(&Scenario::new(
        "shell",
        plan(&[short_run("unused")]),
        vec![
            Step::Say("!printf 'one\\ntwo\\n'"),
            Step::See("two"),
            Step::Compare("a shell command"),
            Step::Say("!echo to-stderr 1>&2; exit 3"),
            Step::See("to-stderr"),
            Step::Compare("a failing shell command"),
            Step::Exit,
        ],
    ));
}

#[test]
fn a_prompt_naming_a_file_outside_the_workspace_looks_the_same() {
    let mut scenario = Scenario::new(
        "outside file",
        plan(&[short_run("Read it.")]),
        vec![
            Step::Say("read ../outside/notes.txt carefully"),
            Step::Compare("the question"),
            Step::Send("\x1b[C"),
            Step::Send("\x1b[D"),
            Step::Send("\r"),
            Step::Pause(1500),
            Step::Compare("after the import"),
            Step::Send("\x15"),
            Step::Say("read ../outside/notes.txt again"),
            Step::Send("\x1b"),
            Step::Pause(1000),
            Step::Compare("declined"),
            Step::Send("\x15"),
            Step::Exit,
        ],
    );
    scenario.outside = &[("outside/notes.txt", "outside notes\n")];
    run(&scenario);
}

#[test]
fn plan_mode_asks_revises_and_executes_the_same() {
    let plan_text = "Plan:\n1. Edit demo.ts\n2. Run the tests\n";
    let revised = "Smaller plan:\n1. Edit demo.ts\n";
    let mut one = short_run(plan_text);
    one.pop();
    one.push(hold("end1"));
    let mut two = short_run(revised);
    two.pop();
    two.push(hold("end2"));
    let three = vec![
        thread_started(),
        turn_started(),
        write_file("demo.ts", "export const result = 3;\n"),
        message(
            "item.started",
            "m1",
            "I updated demo.ts so that result is now 3, and changed nothing else because the plan was small and complete.",
        ),
        message(
            "item.completed",
            "m1",
            "I updated demo.ts so that result is now 3, and changed nothing else because the plan was small and complete.",
        ),
        turn_completed(),
        hold("end3"),
    ];
    let mut scenario = Scenario::new(
        "plan mode",
        plan(&[one, two, three]),
        vec![
            Step::Say("/mode plan"),
            Step::Compare("plan mode on"),
            Step::Say("plan the work"),
            Step::At("end1"),
            Step::Compare("plan streamed"),
            Step::Release("end1"),
            Step::See("Implement in Auto"),
            Step::Compare("the picker"),
            Step::Send("r"),
            Step::Compare("feedback asked"),
            Step::Say("make it smaller"),
            Step::At("end2"),
            Step::Release("end2"),
            Step::See("Implement in Auto"),
            Step::Compare("the revised picker"),
            Step::Send("i"),
            Step::At("end3"),
            Step::Compare("executing"),
            Step::Release("end3"),
            Step::See("I updated demo.ts"),
            Step::Compare("executed"),
            Step::Exit,
        ],
    );
    scenario.files = &[("demo.ts", "export const result = 1;\n")];
    run(&scenario);
}

#[test]
fn leaving_during_a_run_and_resuming_looks_the_same() {
    let steps = vec![
        thread_started(),
        turn_started(),
        message("item.started", "m1", "Partial answer"),
        hold("running"),
        hang(),
    ];
    let mut scenario = Scenario::new(
        "leave and resume",
        plan(&[steps]),
        vec![
            Step::Say("first prompt"),
            Step::At("running"),
            Step::Compare("running"),
            Step::Exit,
        ],
    );
    scenario.resume = Some(vec![Step::Compare("resumed"), Step::Exit]);
    run(&scenario);
}

#[test]
fn two_window_sizes_and_a_resize_look_the_same() {
    let mut scenario = Scenario::new(
        "sizes",
        plan(&[answer(&[
            (MARKDOWN[0], None),
            (MARKDOWN[1], None),
            (MARKDOWN[2], None),
        ])]),
        vec![
            Step::Say("write markdown"),
            Step::At("end"),
            Step::Release("end"),
            Step::See("Done."),
            Step::Compare("finished"),
            Step::Resize(70, 20),
            Step::Compare("narrower"),
            Step::Resize(120, 40),
            Step::Compare("wider"),
            Step::Exit,
        ],
    );
    scenario.sizes = vec![(80, 24), (120, 40)];
    run(&scenario);
}

// ─── Antigravity ──────────────────────────────────────────────────────────────────────────

fn agy_scenario(name: &'static str, invocations: &[Vec<String>], steps: Vec<Step>) -> Scenario {
    let mut scenario = Scenario::new(name, plan(invocations), steps);
    scenario.tool = Tool::Agy;
    scenario
}

#[test]
fn antigravity_streams_a_markdown_answer_and_a_tool_the_same() {
    let steps = vec![
        agy_tool(0, "echo hello", false, ""),
        hold("tool"),
        agy_tool(0, "echo hello", true, "hello\n"),
        agy_delta(MARKDOWN[0]),
        hold("first"),
        agy_delta(MARKDOWN[1]),
        agy_delta(MARKDOWN[2]),
        hold("end"),
        agy_result(&MARKDOWN.concat()),
    ];
    run(&agy_scenario(
        "antigravity answer",
        &[steps],
        vec![
            Step::Say("write markdown"),
            Step::At("tool"),
            Step::Compare("a tool running"),
            Step::Release("tool"),
            Step::At("first"),
            Step::Compare("first piece"),
            Step::Release("first"),
            Step::At("end"),
            Step::Compare("answer complete, process still running"),
            Step::Release("end"),
            Step::See("Done."),
            Step::Compare("after the end"),
            Step::Exit,
        ],
    ));
}

#[test]
fn antigravity_failures_and_interruptions_look_the_same() {
    let failing = vec![
        err("Antigravity authentication expired; sign in with agy."),
        hold("fail"),
        exit(1),
    ];
    let hanging = vec![agy_delta("Partial"), hold("running"), hang()];
    let answer = vec![agy_delta("Second answer."), agy_result("Second answer.")];
    let mut scenario = agy_scenario(
        "antigravity failures",
        &[failing, hanging, answer],
        vec![
            Step::Say("first prompt"),
            Step::At("fail"),
            Step::Release("fail"),
            Step::See("Ask again"),
            Step::Compare("after the failure"),
            Step::Say("second prompt"),
            Step::At("running"),
            Step::Compare("running"),
            Step::CtrlC,
            Step::Compare("after ctrl+c"),
            Step::Say("third prompt"),
            Step::See("Second answer."),
            Step::Compare("third answer"),
            Step::Exit,
        ],
    );
    // Tall enough that nothing scrolls: how many blank rows a frame leaves in the history
    // depends on frame timing, in the reference too.
    scenario.sizes = vec![(100, 40)];
    run(&scenario);
}

// ─── Mistral Vibe ─────────────────────────────────────────────────────────────────────────

#[test]
fn mistral_vibe_streams_an_answer_and_fails_the_same() {
    let answer = vec![
        vibe_message("# Title\n\nFirst paragraph."),
        hold("first"),
        vibe_message("- one\n- two"),
        hold("end"),
        raw("# Title\n\nFirst paragraph.\n\n- one\n- two"),
    ];
    let failing = vec![
        err("Error: Mistral API key missing, please log in."),
        hold("fail"),
        exit(1),
    ];
    let mut scenario = Scenario::new(
        "mistral vibe",
        plan(&[answer, failing]),
        vec![
            Step::Say("write something"),
            Step::At("first"),
            Step::Compare("first message"),
            Step::Release("first"),
            Step::At("end"),
            Step::Compare("both messages, process running"),
            Step::Release("end"),
            Step::See("two"),
            Step::Compare("after the end"),
            Step::Say("again"),
            Step::At("fail"),
            Step::Release("fail"),
            Step::See("Ask again"),
            Step::Compare("after the failure"),
            Step::Exit,
        ],
    );
    scenario.tool = Tool::Vibe;
    scenario.sizes = vec![(100, 40)];
    run(&scenario);
}
