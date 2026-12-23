//! A room whose stand-in claude keeps one conversation per launched name, for restarts of a team,
//! of a child in the middle of its run, and of an agent the user started by hand.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use rimz::agents::{AgentState, AgentStatus};
use rimz::ids::PaneId;
use rimz::store::event::EventKind;

use crate::common::{CommandTimeoutExt, Env, path_with_front, write_definition, write_path_shim};

const REFUSAL: &str = "This session is in Code Mode, which isn't available right now";

pub(super) struct RestartRoom {
    pub(super) env: Env,
    pub(super) agent_bin: PathBuf,
    dir: PathBuf,
}

impl RestartRoom {
    pub(super) fn new() -> Self {
        let env = Env::new();
        env.install_agent_hooks("claude");
        crate::common::trust_claude_project(&env, &env.project_root);
        std::fs::create_dir_all(env.rimz_home()).unwrap();
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = \"host\"\n",
        )
        .unwrap();
        let worker = "description: Worker\nharness: claude\ntools: []";
        write_definition(&env, "agents", "worker", worker, "");
        write_definition(&env, "subagents", "helper", worker, "");
        write_definition(
            &env,
            "teams",
            "duo",
            "layout: lead,second\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}\n  - {role: second, profile: worker}",
            "Complete the work.",
        );
        let dir = env.home_root.join("seats");
        std::fs::create_dir(&dir).unwrap();
        let agent_bin = env.home_root.join("restart-agent-bin");
        write_path_shim(
            &agent_bin,
            "claude",
            &r#"case "${1:-}" in
  --version) printf '2.1.296 (Claude Code)\n'; exit 0;;
  auth|login) exit 1;;
esac
session="seat-$(printf '%s' "${RIMZ_AGENT_NAME:-bare}" | tr -c 'A-Za-z0-9' '-')"
resumed=
for arg in "$@"; do
  [ "$previous" = --resume ] && session=$arg && resumed=1
  previous=$arg
done
printf 'start\n' >> "@DIR@/$session.starts"
if [ -f "@DIR@/$session.refuse" ]; then cat "@DIR@/$session.refuse" >&2; exit 1; fi
while [ -f "@DIR@/$session.hold" ]; do sleep 0.1; done
project="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(printf '%s' "$PWD" | LC_ALL=C tr -c 'A-Za-z0-9' '-')"
mkdir -p "$project"
transcript="$project/$session.jsonl"
[ -s "$transcript" ] || printf '{}\n' > "$transcript"
hook() {
  printf '{"hook_event_name":"%s","session_id":"%s","prompt":"work","transcript_path":"%s","cwd":"%s"}\n' "$1" "$session" "$transcript" "$PWD" \
    | RIMZ_AGENT_PID=$$ '@RIMZ@' hooks feed --source claude >/dev/null 2>&1 || true
}
trap 'hook SessionEnd' EXIT
trap 'exit 0' HUP TERM INT
hook SessionStart
if [ -f '@DIR@/busy' ]; then
  hook UserPromptSubmit
elif [ -z "$resumed" ]; then
  hook UserPromptSubmit
  hook Stop
fi
while IFS= read -r typed; do printf '%s
' "$typed" >> "@DIR@/$session.typed"; done"#
                .replace("@DIR@", &dir.display().to_string())
                .replace("@RIMZ@", &env.rimz_bin().display().to_string()),
        );
        env.write_config(
            &env.project_root,
            &toml::to_string(&serde_json::json!({
                "agents": [{"name": "claude", "env": {"PATH": path_with_front(&agent_bin).to_str().unwrap()}}],
            }))
            .unwrap(),
        );
        env.rimz()
            .args(["trust", "grant"])
            .assert_success_within_timeout("trust fixture provider PATH");
        Self {
            env,
            agent_bin,
            dir,
        }
    }

    pub(super) fn keep_turns_open(&self) {
        std::fs::write(self.dir.join("busy"), "").unwrap();
    }

    pub(super) fn refuse(&self, session: &str) {
        std::fs::write(
            self.dir.join(format!("{session}.refuse")),
            format!("{REFUSAL}\n"),
        )
        .unwrap();
    }

    pub(super) fn accept(&self, session: &str) {
        std::fs::remove_file(self.dir.join(format!("{session}.refuse"))).unwrap();
    }

    pub(super) fn hold_start(&self, session: &str) {
        std::fs::write(self.dir.join(format!("{session}.hold")), "").unwrap();
    }

    pub(super) fn release_start(&self, session: &str) {
        std::fs::remove_file(self.dir.join(format!("{session}.hold"))).unwrap();
    }

    pub(super) fn starts(&self, session: &str) -> usize {
        std::fs::read_to_string(self.dir.join(format!("{session}.starts")))
            .map_or(0, |starts| starts.lines().count())
    }

    pub(super) fn wait_for_an_end(&self, session: &str) {
        self.wait_for_seats("the provider's end to be recorded", |_| {
            self.env.store().read_events().unwrap().iter().any(|event| {
                matches!(event.kind(), EventKind::AgentLifecycle(payload)
                    if payload.event_name.as_deref() == Some("SessionEnd")
                        && payload.observation.agent_id.as_deref() == Some(session))
            })
        });
    }

    pub(super) fn live_seats(&self) -> Vec<AgentState> {
        let mut seats = self
            .env
            .store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents;
        seats.retain(|row| row.agent_id.as_str().starts_with("seat-") && !row.session_over());
        seats.sort_by_key(|row| row.agent_id.clone());
        seats
    }

    pub(super) fn wait_for_seats(
        &self,
        what: &str,
        ready: impl Fn(&[AgentState]) -> bool,
    ) -> Vec<AgentState> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let seats = self.live_seats();
            if ready(&seats) {
                return seats;
            }
            assert!(Instant::now() < deadline, "timed out: {what}: {seats:#?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub(super) fn asleep(&self) -> Vec<(String, PaneId)> {
        rimz::store::hibernate::read(self.env.store().paths())
            .into_iter()
            .map(|entry| (entry.agent_id.to_string(), entry.pane_id))
            .collect()
    }

    pub(super) fn a_team_restart_keeps_the_layout(
        &self,
        rimz: &dyn Fn() -> Command,
        layout: &dyn Fn(&PaneId) -> String,
    ) {
        rimz()
            .args(["teams", "duo", "--bg"])
            .assert_success_within_timeout("launch the team");
        let seats = self.wait_for_seats("both seats to finish a turn", |seats| {
            seats.len() == 2
                && seats
                    .iter()
                    .all(|seat| seat.status == AgentStatus::Success && seat.pane.is_some())
        });
        let session = |role: &str| {
            seats
                .iter()
                .find(|seat| seat.role.as_deref() == Some(role))
                .unwrap()
                .agent_id
                .to_string()
        };
        let (lead, second) = (session("lead"), session("second"));
        let pane = |seats: &[AgentState]| {
            seats
                .iter()
                .map(|seat| {
                    (
                        seat.agent_id.to_string(),
                        seat.pane.clone().unwrap().pane_id,
                    )
                })
                .collect::<Vec<_>>()
        };
        let panes = pane(&seats);
        let layout = || layout(&panes[0].1);
        let before = layout();
        let restart = || {
            rimz()
                .args(["teams", "restart", "duo"])
                .bounded_output_within(Duration::from_secs(90))
                .unwrap()
        };

        let restarted = restart();
        let receipt = String::from_utf8_lossy(&restarted.stdout).into_owned();
        assert!(restarted.status.success(), "{restarted:?}");
        for session in [&lead, &second] {
            assert!(
                receipt.contains(&format!("(resumed session {session})")),
                "{receipt}"
            );
            assert_eq!(self.starts(session), 2);
        }
        assert_eq!(layout(), before);
        assert_eq!(pane(&self.live_seats()), panes);
        self.wait_for_continue(&lead);

        self.refuse(&lead);
        assert_eq!(restart().status.code(), Some(1));
        let refused = restart();
        let receipt = String::from_utf8_lossy(&refused.stdout).into_owned();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(
            receipt.contains(&format!("(resumed session {second})"))
                && receipt.contains("error @")
                && receipt.contains(REFUSAL)
                && receipt.contains("is asleep in its pane"),
            "{receipt}"
        );
        assert_eq!((self.starts(&lead), self.starts(&second)), (4, 4));
        let queued = self.env.store().list_pending_messages().unwrap();
        assert_eq!(queued.len(), 1, "one continue for two tries: {queued:?}");
        assert_eq!(layout(), before);
        assert_eq!(pane(&self.live_seats()), panes);
        assert_eq!(
            self.asleep(),
            panes
                .iter()
                .filter(|(session, _)| *session == lead)
                .cloned()
                .collect::<Vec<_>>()
        );

        self.accept(&lead);
        let recovered = restart();
        assert!(recovered.status.success(), "{recovered:?}");
        assert_eq!(layout(), before);
        assert_eq!(pane(&self.live_seats()), panes);
        assert_eq!(self.asleep(), []);
    }

    fn wait_for_continue(&self, session: &str) {
        let typed = self.dir.join(format!("{session}.typed"));
        self.wait_for_seats("the leader to read its continue", |_| {
            std::fs::read_to_string(&typed).is_ok_and(|typed| typed.contains("continue"))
        });
    }
}

pub(super) fn words(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
