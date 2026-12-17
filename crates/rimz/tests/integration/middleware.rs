use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};

use crate::common::Env;

fn write_config(env: &Env, text: &str) {
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(env.rimz_home().join("config.toml"), text).unwrap();
}

fn cached(env: &Env, name: &str) -> Value {
    let path = env
        .rimz_home()
        .join("cache/middleware-data")
        .join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
}

#[track_caller]
fn text(output: &Output) -> (Option<i32>, String, String) {
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn runs(path: &Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

#[test]
fn refresh_prints_one_line_per_source_and_fails_when_a_refresh_fails() {
    let env = Env::new();
    std::fs::create_dir_all(env.project_root.join(".rimz")).unwrap();
    std::fs::write(
        env.project_root.join(".rimz/config.toml"),
        "[middleware.data.repo]\ncommand = [\"sh\", \"-c\", \"printf 1\"]\n",
    )
    .unwrap();
    let (code, stdout, _) = text(&env.rimz().args(["middleware", "refresh"]).output().unwrap());
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        stdout.starts_with("no middleware data sources declared; add [middleware.data.<name>] to "),
        "a project file declares no source: {stdout}"
    );

    write_config(
        &env,
        concat!(
            "[middleware.data.good]\n",
            "command = [\"sh\", \"-c\", \"printf '{\\\"ok\\\": true}'\"]\n",
            "[middleware.data.bad]\n",
            "command = [\"sh\", \"-c\", \"echo nope >&2; exit 4\"]\n",
        ),
    );
    let first = text(&env.rimz().args(["middleware", "refresh"]).output().unwrap());
    let unknown = text(
        &env.rimz()
            .args(["middleware", "refresh", "good", "nope"])
            .output()
            .unwrap(),
    );
    let not_due = text(
        &env.rimz()
            .args(["middleware", "refresh", "good"])
            .output()
            .unwrap(),
    );
    let forced = text(
        &env.rimz()
            .args(["middleware", "refresh", "--force", "good"])
            .output()
            .unwrap(),
    );

    assert_eq!(
        (first.0, first.1.as_str()),
        (
            Some(1),
            "bad: failed: exited with status 4; stderr: nope\ngood: refreshed\n"
        ),
        "{}",
        first.2
    );
    assert!(
        first
            .2
            .contains("1 middleware data source(s) failed to refresh"),
        "{}",
        first.2
    );
    assert_eq!(
        (unknown.0, unknown.1.as_str()),
        (Some(2), ""),
        "{}",
        unknown.2
    );
    assert!(
        unknown
            .2
            .contains("unknown middleware data source `nope`; declared: bad, good"),
        "{}",
        unknown.2
    );
    assert_eq!(not_due.0, Some(0), "{not_due:?}");
    assert!(
        not_due.1.starts_with("good: not due (read ")
            && not_due.1.contains(" ago, next refresh in "),
        "{not_due:?}"
    );
    assert_eq!(
        (forced.0, forced.1.as_str()),
        (Some(0), "good: refreshed\n"),
        "{forced:?}"
    );
    let good = cached(&env, "good");
    let bad = cached(&env, "bad");
    assert_eq!(
        (
            &good["value"],
            &good["error"],
            &bad["value"],
            &bad["read_at"],
            &bad["error"]
        ),
        (
            &json!({"ok": true}),
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &json!("exited with status 4; stderr: nope")
        ),
        "good {good}\nbad {bad}"
    );
}

#[test]
fn explain_reads_refreshed_sources_and_context_overrides_without_running_a_command() {
    let env = Env::new();
    let count = env.home_root.join("runs");
    let count_arg = toml::Value::from(count.to_string_lossy().into_owned());
    std::fs::create_dir_all(env.rimz_home().join("middleware")).unwrap();
    std::fs::write(
        env.rimz_home().join("middleware/route.js"),
        r#"
        export default function (req, ctx, next) {
            const seats = ctx.data.seats;
            const deploys = ctx.data["deploy-log"];
            log(`seats=${JSON.stringify(seats.value)} deploys=${deploys.error}`);
            return next(req);
        }
        "#,
    )
    .unwrap();
    write_config(
        &env,
        &format!(
            concat!(
                "[agents]\nisolation = \"host\"\n",
                "[middleware]\nlaunch = [\"route\"]\n",
                "[middleware.data.seats]\n",
                "command = [\"sh\", \"-c\", \"echo run >> \\\"$1\\\"; printf '{{\\\"free\\\": 2}}'\", \"sh\", {count}]\n",
                "[middleware.data.deploy-log]\n",
                "command = [\"sh\", \"-c\", \"echo run >> \\\"$1\\\"; exit 4\", \"sh\", {count}]\n",
            ),
            count = count_arg
        ),
    );
    let refresh = text(&env.rimz().args(["middleware", "refresh"]).output().unwrap());
    assert_eq!(refresh.0, Some(1), "{refresh:?}");
    assert_eq!(runs(&count), 2, "{refresh:?}");

    let human = text(
        &env.rimz()
            .args(["agents", "explain", "claude"])
            .output()
            .unwrap(),
    );
    assert_eq!(human.0, Some(0), "{human:?}");
    assert!(
        human.1.contains(
            "  facts:\n    ctx.data.seats\n    ctx.data[\"deploy-log\"] (error: exited with status 4)\n"
        ),
        "{}",
        human.1
    );

    let explain_json = |context: Option<&str>| {
        let mut command = env.rimz();
        command.args(["agents", "explain", "claude", "--json"]);
        if let Some(context) = context {
            command.args(["--context", context]);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let live = explain_json(None);
    assert_eq!(
        live["middleware"]["facts"],
        json!([
            { "kind": "data", "name": "seats" },
            { "kind": "data", "name": "deploy-log", "error": "exited with status 4" },
        ])
    );
    assert_eq!(
        live["middleware"]["logs"][0]["message"],
        json!("seats={\"free\":2} deploys=exited with status 4")
    );

    let overridden = explain_json(Some(
        r#"{"data": {"seats": {"value": {"free": 0}}, "deploy-log": {"value": [], "readAt": "2026-12-17T00:00:00Z"}}}"#,
    ));
    assert_eq!(
        overridden["middleware"]["facts"],
        json!([
            { "kind": "data", "name": "seats" },
            { "kind": "data", "name": "deploy-log" },
        ])
    );
    assert_eq!(
        overridden["middleware"]["logs"][0]["message"],
        json!("seats={\"free\":0} deploys=null")
    );

    let refused = text(
        &env.rimz()
            .args([
                "agents",
                "explain",
                "claude",
                "--context",
                r#"{"data": {"seats": {"stale": true}}}"#,
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(refused.0, Some(2), "{refused:?}");
    assert!(
        refused.2.contains(
            "unknown field `stale` in context data `seats`; valid fields are: value, readAt, ageMs, error"
        ),
        "{refused:?}"
    );
    assert_eq!(runs(&count), 2, "explain never runs a source's command");
}

#[test]
#[cfg(target_os = "linux")]
fn loop_tick_starts_a_refresh_it_does_not_wait_for_and_none_without_a_run_host() {
    let mut seen = Vec::new();
    for case in ["no rooms", "no run host"] {
        let env = Env::new();
        let count = env.home_root.join("runs");
        let gate = env.home_root.join("gate");
        write_config(
            &env,
            &format!(
                concat!(
                    "[middleware.data.probe]\n",
                    "command = [\"sh\", \"-c\", \"echo run >> \\\"$1\\\"; while [ ! -e \\\"$2\\\" ]; do sleep 0.05; done; printf 7\", \"sh\", {}, {}]\n",
                    "timeout = \"20s\"\n",
                ),
                toml::Value::from(count.to_string_lossy().into_owned()),
                toml::Value::from(gate.to_string_lossy().into_owned()),
            ),
        );
        let mut tick = env.rimz();
        tick.args(["loop", "tick"]);
        if case == "no run host" {
            let bin = env.home_root.join("bin-without-systemd-run");
            std::fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink("/bin/sh", bin.join("sh")).unwrap();
            tick.env("INVOCATION_ID", "rimz-test").env("PATH", &bin);
        }
        let output = tick.output().unwrap();
        if output.status.success() {
            let deadline = std::time::Instant::now() + crate::common::wait::LOOP_RUNNER_DEADLINE;
            while runs(&count) == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        std::fs::write(&gate, "").unwrap();
        crate::common::wait::wait_for_commands_to_exit(&env, &["middleware", "refresh"]);
        let record = env.rimz_home().join("cache/middleware-data/probe.json");
        seen.push((
            case,
            output.status.success(),
            runs(&count),
            record
                .exists()
                .then(|| cached(&env, "probe")["value"].clone()),
        ));
    }
    assert_eq!(
        seen,
        vec![
            ("no rooms", true, 1, Some(json!(7))),
            ("no run host", false, 0, None),
        ]
    );
}

#[test]
fn refresh_reports_a_source_that_errors_and_still_refreshes_the_rest() {
    let env = Env::new();
    write_config(
        &env,
        concat!(
            "[middleware.data.a]\ncommand = [\"sh\", \"-c\", \"printf 1\"]\n",
            "[middleware.data.b]\ncommand = [\"sh\", \"-c\", \"printf 2\"]\n",
        ),
    );
    let lock = env.rimz_home().join("cache/middleware-data/a.lock");
    std::fs::create_dir_all(&lock).unwrap();

    let (code, stdout, stderr) =
        text(&env.rimz().args(["middleware", "refresh"]).output().unwrap());

    assert_eq!(
        (code, stdout.as_str()),
        (
            Some(1),
            format!(
                "a: failed: could not open lock file {}: Is a directory (os error 21)\nb: refreshed\n",
                lock.display()
            )
            .as_str()
        ),
        "{stderr}"
    );
    assert_eq!(cached(&env, "b")["value"], json!(2));
}
