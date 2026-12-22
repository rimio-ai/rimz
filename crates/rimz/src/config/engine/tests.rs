use std::collections::BTreeMap;
use std::path::PathBuf;

use super::*;

#[derive(Default)]
struct World {
    broken: BTreeMap<&'static str, DefinitionCause>,
    unavailable: Vec<(&'static str, &'static str)>,
    tiers: TierConfig,
}

impl World {
    fn broken(mut self, kind: &'static str, cause: DefinitionCause) -> Self {
        self.broken.insert(kind, cause);
        self
    }

    fn unavailable(mut self, kind: &'static str, model: &'static str) -> Self {
        self.unavailable.push((kind, model));
        self
    }

    fn tiers(mut self, toml: &str) -> Self {
        self.tiers = toml::from_str(toml).expect("test tier table parses");
        self
    }

    fn run(
        &self,
        entry: impl FnOnce(&TierConfig, &mut Probe<'_, ()>) -> Result<(Engine, ()), EngineErr>,
    ) -> String {
        let mut build = |kind: &str, _: Option<&'static Variant>, _: Option<&str>| {
            self.broken.get(kind).map_or(Ok(()), |cause| {
                Err(DefinitionErr {
                    path: PathBuf::from("probe.md"),
                    message: format!("{kind} does not build"),
                    cause: cause.clone(),
                })
            })
        };
        let mut unavailable = |kind: &str, model: &str| {
            self.unavailable
                .contains(&(kind, model))
                .then_some(TierSkipReason::LoggedOut)
        };
        let mut probe = Probe {
            build: &mut build,
            unavailable: &mut unavailable,
        };
        match entry(&self.tiers, &mut probe) {
            Ok((engine, ())) => spell(&engine),
            Err(error) => spell_err(&error),
        }
    }
}

fn spell(engine: &Engine) -> String {
    let model = match &engine.model {
        Model::Named(model) => model.as_str(),
        Model::FromBase => "base",
        Model::Unset => "unset",
    };
    let tier = engine.tier.as_ref().map_or_else(
        || "-".to_owned(),
        |stamp| {
            let mut tier = stamp.tier.to_string();
            if let Some(used) = stamp.used_tier {
                tier.push_str(&format!("^{used}"));
            }
            for skip in &stamp.skipped {
                tier.push_str(&format!(" skip:{}", skip.model));
            }
            for pass in &stamp.unbuildable {
                tier.push_str(&format!(" unbuilt:{}", pass.model));
            }
            tier
        },
    );
    format!(
        "{}/{}/{model}/{tier}",
        engine.kind,
        engine.variant.map_or("-", |variant| variant.name)
    )
}

fn spell_err(error: &EngineErr) -> String {
    let name = match error {
        EngineErr::Conflict(_) => "Conflict",
        EngineErr::Harness(_) => "Harness",
        EngineErr::Unbuildable(error)
            if matches!(error.cause, DefinitionCause::DependsOnFailed { .. }) =>
        {
            "DependsOnFailed"
        }
        EngineErr::Unbuildable(_) => "Unbuildable",
        EngineErr::NoEligible {
            blocked: Some(_), ..
        } => "NoEligible(blocked)",
        EngineErr::NoEligible { .. } => "NoEligible",
        EngineErr::KindChanged { .. } => "KindChanged",
    };
    format!("{name}: {error}")
}

fn rt(name: &str) -> agents::Runtime {
    agents::find_runtime(name).expect("registered runtime")
}

fn mini() -> Option<&'static Variant> {
    agents::find_runtime("opencode-mini").and_then(|runtime| runtime.variant)
}

fn failed_parent() -> DefinitionCause {
    DefinitionCause::DependsOnFailed {
        name: "parent".to_owned(),
        subagent: false,
    }
}

fn lines<'a>(kind: &'a str, model: Option<&'a str>) -> Lines<'a> {
    Lines {
        kind,
        variant: None,
        model,
        family: (!kind.is_empty()).then_some(kind),
    }
}

fn prefer(family: Option<&str>) -> TierPreference {
    TierPreference {
        model: None,
        family: family.map(str::to_owned),
    }
}

fn def<'a>(
    name: &'a str,
    kind: &'a str,
    model: Option<&'a str>,
    tier: Option<ModelTier>,
) -> Side<'a> {
    Side {
        name,
        kind,
        variant: None,
        model,
        tier,
        inherit_model: false,
        preference: family(kind),
        file_backed: true,
    }
}

fn launch_of<'a>(l: Side<'a>, harness: Option<agents::Runtime>) -> Launch<'a> {
    let target_kind = if l.file_backed {
        HarnessTargetKind::AgentProfile
    } else {
        HarnessTargetKind::BareHarness
    };
    Launch {
        l,
        target_kind,
        target_name: None,
        base_model: None,
        harness,
        role: None,
        model: None,
        tier: None,
        parent: None,
    }
}

fn resume_of<'a>(session: &'a str, l: Side<'a>) -> Resume<'a> {
    Resume {
        session,
        l,
        harness: None,
        model: None,
        tier: None,
        recorded: None,
        stamp: None,
    }
}

fn stamp(tier: ModelTier, model: &str) -> TierStamp {
    TierStamp {
        tier,
        model: model.to_owned(),
        used_tier: None,
        skipped: Vec::new(),
        unbuildable: Vec::new(),
    }
}

#[test]
fn each_entry_chooses_kind_model_tier_and_variant_by_one_rule() {
    use ModelTier::{Intern, Junior, Principal, Senior};
    let world = World::default;
    let senior_stamp = stamp(Senior, "astra");
    let rows: Vec<(&str, String, &str)> = vec![
        (
            "file: a model of its own kind stays",
            world().run(|t, p| file(&lines("claude", Some("sonnet")), None, &prefer(None), t, p)),
            "claude/-/sonnet/-",
        ),
        (
            "file: another provider's model moves the kind",
            world().run(|t, p| file(&lines("claude", Some("astra")), None, &prefer(None), t, p)),
            "codex/-/astra/-",
        ),
        (
            "file: another provider's bracketed model moves the kind",
            world().run(|t, p| {
                file(
                    &lines("antigravity", Some("opus[1m]")),
                    None,
                    &prefer(None),
                    t,
                    p,
                )
            }),
            "claude/-/opus[1m]/-",
        ),
        (
            "file: a model client keeps any model and its variant",
            world().run(|t, p| {
                let lines = Lines {
                    variant: mini(),
                    ..lines("opencode", Some("opus"))
                };
                file(&lines, None, &prefer(None), t, p)
            }),
            "opencode/opencode-mini/opus/-",
        ),
        (
            "file: a model no provider owns runs on the family",
            world().run(|t, p| {
                let lines = Lines {
                    family: Some("codex"),
                    ..lines("codex", Some("local-model"))
                };
                file(&lines, None, &prefer(None), t, p)
            }),
            "codex/-/local-model/-",
        ),
        (
            "file: a model no provider owns with no family refuses",
            world().run(|t, p| file(&lines("", Some("local-model")), None, &prefer(None), t, p)),
            "Conflict: model names no runtime and the chain has no family; set `harness`",
        ),
        (
            "file: a tier walks its family first",
            world().run(|t, p| {
                file(
                    &lines("codex", None),
                    Some(Senior),
                    &prefer(Some("codex")),
                    t,
                    p,
                )
            }),
            "codex/-/astra/senior",
        ),
        (
            "file: a tier passes over a kind that does not build",
            world()
                .broken("codex", DefinitionCause::Invalid)
                .run(|t, p| {
                    file(
                        &lines("codex", None),
                        Some(Senior),
                        &prefer(Some("codex")),
                        t,
                        p,
                    )
                }),
            "claude/-/opus/senior unbuilt:astra",
        ),
        (
            "file: a tier passes over an unavailable model",
            world().unavailable("claude", "opus").run(|t, p| {
                file(
                    &lines("claude", None),
                    Some(Senior),
                    &prefer(Some("claude")),
                    t,
                    p,
                )
            }),
            "codex/-/astra/senior skip:opus",
        ),
        (
            "file: a tier with no family takes the table's order",
            world().run(|t, p| file(&lines("", None), Some(Junior), &prefer(None), t, p)),
            "codex/-/sol/junior",
        ),
        (
            "file: a tier climbs to the next row with an entry that builds",
            world()
                .tiers("junior = [\"sonnet\"]")
                .broken("claude", DefinitionCause::Invalid)
                .run(|t, p| {
                    file(
                        &lines("codex", None),
                        Some(Junior),
                        &prefer(Some("codex")),
                        t,
                        p,
                    )
                }),
            "codex/-/astra/junior^senior unbuilt:sonnet",
        ),
        (
            "file: a tier on a model client runs the first entry there",
            world().run(|t, p| {
                let lines = Lines {
                    variant: mini(),
                    ..lines("opencode", None)
                };
                file(&lines, Some(Senior), &prefer(Some("opencode")), t, p)
            }),
            "opencode/opencode-mini/opus/senior",
        ),
        (
            "file: a tier blocked by a failed dependency names it",
            world().broken("claude", failed_parent()).run(|t, p| {
                file(
                    &lines("claude", None),
                    Some(Principal),
                    &prefer(Some("claude")),
                    t,
                    p,
                )
            }),
            "NoEligible(blocked): no eligible model at tier principal or above; claude: claude does not \
             build",
        ),
        (
            "file: a build blocked by a failed dependency stays typed",
            world()
                .broken("claude", failed_parent())
                .run(|t, p| file(&lines("claude", Some("sonnet")), None, &prefer(None), t, p)),
            "DependsOnFailed: claude does not build",
        ),
        (
            "file: any other build failure is typed",
            world()
                .broken("claude", DefinitionCause::Invalid)
                .run(|t, p| file(&lines("claude", Some("sonnet")), None, &prefer(None), t, p)),
            "Unbuildable: claude does not build",
        ),
        (
            "launch: no flags runs L's own model",
            world().run(|t, p| {
                launch(
                    &launch_of(def("rev", "claude", Some("sonnet"), None), None),
                    t,
                    p,
                )
            }),
            "claude/-/sonnet/-",
        ),
        (
            "launch: --model moves a file's kind to the model's provider",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("astra"),
                    ..launch_of(def("rev", "claude", Some("sonnet"), None), None)
                };
                launch(&req, t, p)
            }),
            "codex/-/astra/-",
        ),
        (
            "launch: --model grok- moves a single-provider profile to grok",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("grok-4.7"),
                    ..launch_of(def("rev", "codex", Some("astra"), None), None)
                };
                launch(&req, t, p)
            }),
            "grok/-/grok-4.7/-",
        ),
        (
            "launch: --model grok- on a model-client file keeps its kind",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("grok-4.7"),
                    ..launch_of(def("worker", "pi", None, None), None)
                };
                launch(&req, t, p)
            }),
            "pi/-/grok-4.7/-",
        ),
        (
            "launch: --model grok- runs on a model-client harness",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("grok-4.7"),
                    ..launch_of(
                        def("rev", "codex", Some("astra"), None),
                        Some(rt("opencode")),
                    )
                };
                launch(&req, t, p)
            }),
            "opencode/-/grok-4.7/-",
        ),
        (
            "launch: --model grok- under an incompatible harness refuses",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("grok-4.7"),
                    ..launch_of(def("rev", "codex", None, None), Some(rt("codex")))
                };
                launch(&req, t, p)
            }),
            "Harness: `grok-4.7` is a Grok model, and harness `codex` cannot run it; pass a Codex `model` or drop `harness`.",
        ),
        (
            "launch: --model on a bare name keeps its kind",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("astra"),
                    ..launch_of(Side::bare("claude", "claude", None), None)
                };
                launch(&req, t, p)
            }),
            "claude/-/astra/-",
        ),
        (
            "launch: --model runs on harness's kind",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("astra"),
                    ..launch_of(
                        def("rev", "claude", Some("sonnet"), None),
                        Some(rt("codex")),
                    )
                };
                launch(&req, t, p)
            }),
            "codex/-/astra/-",
        ),
        (
            "launch: --model of another provider than harness refuses",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("opus"),
                    ..launch_of(def("rev", "claude", None, None), Some(rt("codex")))
                };
                launch(&req, t, p)
            }),
            "Harness: `opus` is a Claude model, and harness `codex` cannot run it; pass a Codex `model` or drop `harness`.",
        ),
        (
            "launch: --tier and --model refuse together",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("opus"),
                    tier: Some(Senior),
                    ..launch_of(def("rev", "claude", None, None), None)
                };
                launch(&req, t, p)
            }),
            "Conflict: choose one of --tier and --model",
        ),
        (
            "launch: a tier passed as --model refuses",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("senior"),
                    ..launch_of(def("rev", "claude", None, None), None)
                };
                launch(&req, t, p)
            }),
            "Conflict: use `--tier senior`",
        ),
        (
            "launch: --tier walks under harness's eligible entries",
            world().run(|t, p| {
                let req = Launch {
                    tier: Some(Senior),
                    ..launch_of(
                        def("rev", "claude", Some("sonnet"), None),
                        Some(rt("codex")),
                    )
                };
                launch(&req, t, p)
            }),
            "codex/-/astra/senior",
        ),
        (
            "launch: --tier walks under L's preference",
            world().run(|t, p| {
                let req = Launch {
                    tier: Some(Senior),
                    ..launch_of(def("rev", "codex", Some("sol"), None), None)
                };
                launch(&req, t, p)
            }),
            "codex/-/astra/senior",
        ),
        (
            "launch: --tier on a bare name walks under its kind's family",
            world().run(|t, p| {
                let req = Launch {
                    tier: Some(Senior),
                    ..launch_of(Side::bare("claude", "claude", None), None)
                };
                launch(&req, t, p)
            }),
            "claude/-/opus/senior",
        ),
        (
            "launch: a role's model of another provider moves L there",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    ..launch_of(def("rev", "claude", Some("sonnet"), None), None)
                };
                launch(&req, t, p)
            }),
            "codex/-/astra/-",
        ),
        (
            "launch: a role's bracketed model moves L to the base's provider",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("opus[1m]"),
                    ..launch_of(def("rev", "antigravity", Some("neon"), None), None)
                };
                launch(&req, t, p)
            }),
            "claude/-/opus[1m]/-",
        ),
        (
            "launch: a role's model yields to --model",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    model: Some("sonnet"),
                    ..launch_of(def("rev", "claude", None, None), None)
                };
                launch(&req, t, p)
            }),
            "claude/-/sonnet/-",
        ),
        (
            "launch: a role's model yields to --tier",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    tier: Some(Senior),
                    ..launch_of(def("rev", "claude", None, None), None)
                };
                launch(&req, t, p)
            }),
            "claude/-/opus/senior",
        ),
        (
            "launch: a role's model under harness alone refuses",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    ..launch_of(def("rev", "codex", None, None), Some(rt("claude")))
                };
                launch(&req, t, p)
            }),
            "Harness: Agent profile `rev` runs `astra`, a Codex model; `harness` alone does not change the model. Pass the `model` you want; it moves `rev` to that model's provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "launch: a role's model under same-kind harness alone still refuses",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    ..launch_of(def("lead", "claude", None, None), Some(rt("claude")))
                };
                launch(&req, t, p)
            }),
            "Harness: Agent profile `lead` runs `astra`, a Codex model; `harness` alone does not change the model. Pass the `model` you want; it moves `lead` to that model's provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "launch: a role's model under matching-kind harness alone still refuses",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    ..launch_of(def("lead", "claude", None, None), Some(rt("codex")))
                };
                launch(&req, t, p)
            }),
            "Harness: Agent profile `lead` runs `astra`, a Codex model; `harness` alone does not change the model. Pass the `model` you want; it moves `lead` to that model's provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "launch: --tier under a model-client harness keeps its variant",
            world().run(|t, p| {
                let req = Launch {
                    tier: Some(Senior),
                    ..launch_of(def("rev", "claude", None, None), Some(rt("opencode-mini")))
                };
                launch(&req, t, p)
            }),
            "opencode/opencode-mini/opus/senior",
        ),
        (
            "launch: --tier under a harness climbs to an eligible row",
            world().tiers("junior = [\"sonnet\"]").run(|t, p| {
                let req = Launch {
                    tier: Some(Junior),
                    ..launch_of(def("rev", "codex", None, None), Some(rt("codex")))
                };
                launch(&req, t, p)
            }),
            "codex/-/astra/junior^senior",
        ),
        (
            "launch: a harness alone on a profile with a model refuses",
            world().run(|t, p| {
                let req = launch_of(
                    def("rev", "claude", Some("sonnet"), None),
                    Some(rt("codex")),
                );
                launch(&req, t, p)
            }),
            "Harness: Agent profile `rev` runs `sonnet`, a Claude model; `harness` alone does not change the model. Pass the `model` you want; it moves `rev` to that model's provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "launch: a model-client harness alone on a profile with a model refuses",
            world().run(|t, p| {
                let req = launch_of(
                    def("rev", "claude", Some("sonnet"), None),
                    Some(rt("opencode")),
                );
                launch(&req, t, p)
            }),
            "Harness: Agent profile `rev` runs `sonnet`, a Claude model; `harness` alone does not change the model. Pass the `model` you want; it moves `rev` to that model's provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "launch: a harness alone on a tiered profile refuses",
            world().run(|t, p| {
                let req = launch_of(def("rev", "codex", None, Some(Senior)), Some(rt("claude")));
                launch(&req, t, p)
            }),
            "Harness: Agent profile `rev` runs the senior tier; `harness` alone does not change the model. Pass the `model` you want; it moves `rev` to that model's provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "launch: the variant is harness's when harness is given",
            world().run(|t, p| {
                let l = Side {
                    variant: mini(),
                    ..def("rev", "opencode", None, None)
                };
                let req = Launch {
                    model: Some("sonnet"),
                    ..launch_of(l, Some(rt("opencode")))
                };
                launch(&req, t, p)
            }),
            "opencode/-/sonnet/-",
        ),
        (
            "launch: the variant is L's with no harness",
            world().run(|t, p| {
                launch(
                    &launch_of(Side::bare("opencode-mini", "opencode", mini()), None),
                    t,
                    p,
                )
            }),
            "opencode/opencode-mini/base/-",
        ),
        (
            "launch: --tier with harness sets aside L's own tier",
            world().run(|t, p| {
                let req = Launch {
                    tier: Some(Intern),
                    ..launch_of(
                        def("principal", "claude", None, Some(Principal)),
                        Some(rt("codex")),
                    )
                };
                launch(&req, t, p)
            }),
            "codex/-/luna/intern",
        ),
        (
            "launch: --tier on a model-client file takes the first entry on its row",
            world().unavailable("opencode", "haiku").run(|t, p| {
                let req = Launch {
                    tier: Some(Junior),
                    ..launch_of(def("worker", "opencode", None, Some(Junior)), None)
                };
                launch(&req, t, p)
            }),
            "opencode/-/sol/junior",
        ),
        (
            "launch: --tier under a model-client harness takes the first entry on its row",
            world().unavailable("claude", "sonnet").run(|t, p| {
                let req = Launch {
                    tier: Some(Junior),
                    ..launch_of(
                        def("native", "claude", None, Some(Junior)),
                        Some(rt("opencode")),
                    )
                };
                launch(&req, t, p)
            }),
            "opencode/-/sol/junior",
        ),
        (
            "launch: --tier on a bare variant name keeps its variant",
            world().run(|t, p| {
                let req = Launch {
                    tier: Some(Junior),
                    ..launch_of(Side::bare("opencode-mini", "opencode", mini()), None)
                };
                launch(&req, t, p)
            }),
            "opencode/opencode-mini/sol/junior",
        ),
        (
            "launch: --model of another provider runs on a model-client harness",
            world().run(|t, p| {
                let req = Launch {
                    model: Some("sonnet"),
                    ..launch_of(
                        def("planner", "claude", Some("sonnet"), None),
                        Some(rt("pi")),
                    )
                };
                launch(&req, t, p)
            }),
            "pi/-/sonnet/-",
        ),
        (
            "launch: --model on a model-client file keeps its kind",
            world()
                .broken("claude", DefinitionCause::Invalid)
                .run(|t, p| {
                    let req = Launch {
                        model: Some("sonnet"),
                        ..launch_of(def("worker", "pi", None, None), None)
                    };
                    launch(&req, t, p)
                }),
            "pi/-/sonnet/-",
        ),
        (
            "launch: --model passes over no availability",
            world().unavailable("codex", "astra").run(|t, p| {
                let req = Launch {
                    model: Some("astra"),
                    ..launch_of(def("exact", "claude", Some("claude-future"), None), None)
                };
                launch(&req, t, p)
            }),
            "codex/-/astra/-",
        ),
        (
            "launch: an untiered launch passes over no availability",
            world().unavailable("claude", "opus").run(|t, p| {
                launch(
                    &launch_of(def("concrete", "claude", Some("opus"), None), None),
                    t,
                    p,
                )
            }),
            "claude/-/opus/-",
        ),
        (
            "launch: L's tier takes its first entry when every entry is unavailable",
            world()
                .unavailable("claude", "opus")
                .unavailable("codex", "astra")
                .unavailable("claude", "fable")
                .run(|t, p| {
                    launch(
                        &launch_of(def("worker", "claude", None, Some(Senior)), None),
                        t,
                        p,
                    )
                }),
            "claude/-/opus/senior",
        ),
        (
            "launch: with routing off L's tier asks no availability",
            world()
                .tiers("routing = \"off\"")
                .unavailable("claude", "opus")
                .run(|t, p| {
                    launch(
                        &launch_of(def("worker", "claude", None, Some(Senior)), None),
                        t,
                        p,
                    )
                }),
            "claude/-/opus/senior",
        ),
        (
            "launch: harness whose build fails is typed",
            world()
                .broken("codex", DefinitionCause::Invalid)
                .run(|t, p| {
                    let req = Launch {
                        model: Some("astra"),
                        ..launch_of(def("rev", "claude", None, None), Some(rt("codex")))
                    };
                    launch(&req, t, p)
                }),
            "Unbuildable: codex does not build",
        ),
        (
            "resume: the record's model keeps the stamp it matches",
            world().run(|t, p| {
                let req = Resume {
                    recorded: Some(Some("astra")),
                    stamp: Some(&senior_stamp),
                    ..resume_of("codex", def("rev", "codex", None, Some(Senior)))
                };
                resume(&req, t, p)
            }),
            "codex/-/astra/senior",
        ),
        (
            "resume: the record's model wins over the stamp's",
            world().run(|t, p| {
                let req = Resume {
                    recorded: Some(Some("sol")),
                    stamp: Some(&senior_stamp),
                    ..resume_of("codex", def("rev", "codex", None, Some(Senior)))
                };
                resume(&req, t, p)
            }),
            "codex/-/sol/-",
        ),
        (
            "resume: a record with no model runs with none",
            world().run(|t, p| {
                let req = Resume {
                    recorded: Some(None),
                    stamp: Some(&senior_stamp),
                    ..resume_of("codex", def("rev", "codex", Some("sol"), None))
                };
                resume(&req, t, p)
            }),
            "codex/-/unset/-",
        ),
        (
            "resume: with no record the stamp's model runs",
            world().run(|t, p| {
                let req = Resume {
                    stamp: Some(&senior_stamp),
                    ..resume_of("codex", def("rev", "codex", None, Some(Senior)))
                };
                resume(&req, t, p)
            }),
            "codex/-/astra/senior",
        ),
        (
            "resume: --tier takes its own row on the session's kind",
            world().run(|t, p| {
                let req = Resume {
                    tier: Some(Senior),
                    ..resume_of("claude", def("rev", "claude", Some("sonnet"), None))
                };
                resume(&req, t, p)
            }),
            "claude/-/opus/senior",
        ),
        (
            "resume: --tier never climbs",
            world().tiers("junior = [\"sonnet\"]").run(|t, p| {
                let req = Resume {
                    tier: Some(Junior),
                    ..resume_of("codex", def("rev", "codex", None, None))
                };
                resume(&req, t, p)
            }),
            "NoEligible: tier junior has no entry for codex; tiers carrying codex: intern, senior",
        ),
        (
            "resume: --tier takes its first entry when none is available",
            world().unavailable("codex", "astra").run(|t, p| {
                let req = Resume {
                    tier: Some(Senior),
                    ..resume_of("codex", def("rev", "codex", None, None))
                };
                resume(&req, t, p)
            }),
            "codex/-/astra/senior",
        ),
        (
            "resume: --tier on a model client takes any provider's entry",
            world().run(|t, p| {
                let req = Resume {
                    tier: Some(Senior),
                    ..resume_of("opencode", Side::bare("opencode-mini", "opencode", mini()))
                };
                resume(&req, t, p)
            }),
            "opencode/opencode-mini/opus/senior",
        ),
        (
            "resume: --tier on a model client walks its row as a fresh launch does",
            world().unavailable("pi", "haiku").run(|t, p| {
                let req = Resume {
                    tier: Some(Junior),
                    ..resume_of("pi", def("planner", "pi", None, None))
                };
                resume(&req, t, p)
            }),
            "pi/-/sol/junior",
        ),
        (
            "resume: --model runs as given on the session's kind",
            world().run(|t, p| {
                let req = Resume {
                    model: Some("luna"),
                    stamp: Some(&senior_stamp),
                    ..resume_of("codex", def("rev", "codex", None, Some(Senior)))
                };
                resume(&req, t, p)
            }),
            "codex/-/luna/-",
        ),
        (
            "resume: --model naming a tier refuses with the fix",
            world().run(|t, p| {
                let req = Resume {
                    model: Some("senior"),
                    ..resume_of("codex", def("rev", "codex", None, None))
                };
                resume(&req, t, p)
            }),
            "Conflict: use `--tier senior`",
        ),
        (
            "resume: --model of another provider refuses",
            world().run(|t, p| {
                let req = Resume {
                    model: Some("opus"),
                    recorded: Some(Some("sol")),
                    ..resume_of("codex", def("rev", "codex", Some("sol"), None))
                };
                resume(&req, t, p)
            }),
            "Conflict: this session is codex, but --model opus runs on claude; resume with a codex \
             model or launch fresh",
        ),
        (
            "resume: --model of another provider runs on a model client",
            world().run(|t, p| {
                let req = Resume {
                    model: Some("opus"),
                    ..resume_of("pi", def("planner", "pi", None, None))
                };
                resume(&req, t, p)
            }),
            "pi/-/opus/-",
        ),
        (
            "resume: harness of another kind refuses",
            world().run(|t, p| {
                let req = Resume {
                    harness: Some(rt("claude")),
                    ..resume_of("codex", def("rev", "codex", Some("sol"), None))
                };
                resume(&req, t, p)
            }),
            "Conflict: this session is codex, but --harness claude is claude; resume with the same harness (or a launch variant of it) or launch fresh",
        ),
        (
            "resume: same-kind variant harness switches interface and keeps record",
            world().run(|t, p| {
                let req = Resume {
                    harness: Some(rt("opencode-mini")),
                    recorded: Some(Some("sol")),
                    ..resume_of("opencode", def("rev", "opencode", Some("sonnet"), None))
                };
                resume(&req, t, p)
            }),
            "opencode/opencode-mini/sol/-",
        ),
        (
            "resume: explicit full-kind harness clears an inherited variant",
            world().run(|t, p| {
                let l = Side {
                    variant: mini(),
                    ..def("rev", "opencode", Some("sonnet"), None)
                };
                let req = Resume {
                    harness: Some(rt("opencode")),
                    recorded: Some(Some("sol")),
                    ..resume_of("opencode", l)
                };
                resume(&req, t, p)
            }),
            "opencode/-/sol/-",
        ),
        (
            "resume: --tier on a bare provider name takes its own row",
            world().run(|t, p| {
                let req = Resume {
                    tier: Some(Junior),
                    ..resume_of("claude", Side::bare("claude", "claude", None))
                };
                resume(&req, t, p)
            }),
            "claude/-/sonnet/junior",
        ),
        (
            "resume: L moved to another kind and the session's kind does not build",
            world()
                .broken("claude", DefinitionCause::Invalid)
                .run(|t, p| {
                    resume(
                        &resume_of("claude", def("rev", "codex", Some("astra"), None)),
                        t,
                        p,
                    )
                }),
            "KindChanged: now resolves to codex, but this session is claude",
        ),
        (
            "resume: L moved to another kind but the session's kind builds",
            world().run(|t, p| {
                resume(
                    &resume_of("claude", def("rev", "codex", Some("astra"), None)),
                    t,
                    p,
                )
            }),
            "claude/-/base/-",
        ),
        (
            "resume: L's bracketed model owned by the session's kind survives the switch",
            world().run(|t, p| {
                resume(
                    &resume_of("claude", def("rev", "pi", Some("opus[1m]"), None)),
                    t,
                    p,
                )
            }),
            "claude/-/opus[1m]/-",
        ),
        (
            "resume: a failed build on the session's own kind stays typed",
            world().broken("codex", failed_parent()).run(|t, p| {
                let req = Resume {
                    recorded: Some(Some("sol")),
                    ..resume_of("codex", def("rev", "codex", Some("sol"), None))
                };
                resume(&req, t, p)
            }),
            "DependsOnFailed: codex does not build",
        ),
    ];
    let (labels, actual): (Vec<_>, Vec<_>) = rows
        .iter()
        .map(|(label, actual, _)| (*label, format!("{label}: {actual}")))
        .unzip();
    let expected: Vec<_> = rows
        .iter()
        .zip(&labels)
        .map(|((_, _, expected), label)| format!("{label}: {expected}"))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn model_inherit_chooses_parent_engine_and_enforces_refusals() {
    let inherit_side = |name: &'static str, kind: &'static str| Side {
        name,
        kind,
        variant: None,
        model: None,
        tier: None,
        inherit_model: true,
        preference: if kind.is_empty() {
            TierPreference::default()
        } else {
            family(kind)
        },
        file_backed: true,
    };
    let claude_parent = ParentEngine::Resolved {
        kind: "claude".to_owned(),
        model: Some("claude-opus-4-8".to_owned()),
    };
    let claude_no_model = ParentEngine::Resolved {
        kind: "claude".to_owned(),
        model: None,
    };
    let pi_claude_model = ParentEngine::Resolved {
        kind: "pi".to_owned(),
        model: Some("anthropic/claude-opus-4-6".to_owned()),
    };
    let unsupported_parent = ParentEngine::Unsupported {
        kind: "antigravity".to_owned(),
        reason: "`model: inherit` is not supported for antigravity parents; pass `model` at launch"
            .to_owned(),
    };

    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "claude/-/claude-opus-4-8/-",
        "kindless model: inherit must take parent kind and current model"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&pi_claude_model),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "pi/-/anthropic/claude-opus-4-6/-",
        "Pi parent on a Claude model must stay on Pi rather than moving to Claude"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                ..launch_of(inherit_side("pinned", "claude"), None)
            };
            launch(&req, t, p)
        }),
        "claude/-/claude-opus-4-8/-",
        "pinned same-kind model: inherit must take parent current model"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_no_model),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "claude/-/base/-",
        "parent with no model must run on parent kind with Model::FromBase"
    );
    let mismatch = World::default().run(|t, p| {
        let req = Launch {
            parent: Some(&claude_parent),
            ..launch_of(inherit_side("pinned", "codex"), None)
        };
        launch(&req, t, p)
    });
    assert!(
        mismatch.starts_with("Conflict:")
            && mismatch.contains("codex")
            && mismatch.contains("claude"),
        "pinned mismatched kind must refuse: {mismatch}"
    );
    for harness in ["codex", "pi"] {
        let harness_alone = World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                ..launch_of(inherit_side("general", ""), Some(rt(harness)))
            };
            launch(&req, t, p)
        });
        assert!(
            harness_alone.starts_with("Harness:") && harness_alone.contains("inherits your model"),
            "{harness}: launch-time harness alone on model: inherit must refuse: {harness_alone}"
        );
    }
    let harness_incompatible = World::default().run(|t, p| {
        let req = Launch {
            parent: Some(&claude_parent),
            model: Some("claude-opus-4-8"),
            ..launch_of(inherit_side("general", ""), Some(rt("codex")))
        };
        launch(&req, t, p)
    });
    assert!(
        harness_incompatible.starts_with("Harness:")
            && harness_incompatible.contains("`claude-opus-4-8` is a Claude model")
            && harness_incompatible.contains("harness `codex`"),
        "incompatible explicit model with harness must refuse: {harness_incompatible}"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                model: Some("claude-opus-4-8"),
                ..launch_of(inherit_side("general", ""), Some(rt("pi")))
            };
            launch(&req, t, p)
        }),
        "pi/-/claude-opus-4-8/-",
        "compatible explicit model with model-client harness must succeed"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                model: Some("gpt-5.5"),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "codex/-/gpt-5.5/-",
        "explicit launch-time --model must win over model: inherit"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = launch_of(inherit_side("pinned", "claude"), None);
            launch(&req, t, p)
        }),
        "claude/-/base/-",
        "no parent with pinned agent kind must run on that kind with Model::FromBase"
    );
    let no_parent = World::default().run(|t, p| {
        let req = launch_of(inherit_side("general", ""), None);
        launch(&req, t, p)
    });
    assert!(
        no_parent.starts_with("Conflict:")
            && no_parent.contains("pass `--model`")
            && !no_parent.contains("--tier")
            && !no_parent.contains("pass `--harness`"),
        "kindless model: inherit with no parent must refuse advising --model without --tier: {no_parent}"
    );
    let no_parent_harness_alone = World::default().run(|t, p| {
        let req = launch_of(inherit_side("general", ""), Some(rt("claude")));
        launch(&req, t, p)
    });
    assert!(
        no_parent_harness_alone.starts_with("Harness:")
            && no_parent_harness_alone.contains("inherits your model"),
        "kindless model: inherit with no parent and --harness alone must refuse for missing model: {no_parent_harness_alone}"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                model: Some("sonnet"),
                ..launch_of(inherit_side("general", ""), Some(rt("claude")))
            };
            launch(&req, t, p)
        }),
        "claude/-/sonnet/-"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                model: Some("sonnet"),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "claude/-/sonnet/-"
    );
    let unsupported = World::default().run(|t, p| {
        let req = Launch {
            parent: Some(&unsupported_parent),
            ..launch_of(inherit_side("general", ""), None)
        };
        launch(&req, t, p)
    });
    assert!(
        unsupported.starts_with("Conflict:")
            && unsupported.contains("antigravity")
            && unsupported.contains("model"),
        "unsupported parent kind must refuse: {unsupported}"
    );
    let flag_inherit = check_flags(
        None,
        Some("inherit"),
        None,
        &crate::config::models::ModelsConfig::default(),
    )
    .expect_err("--model inherit must refuse")
    .to_string();
    assert!(
        flag_inherit.contains("not a launch model"),
        "{flag_inherit}"
    );
}

#[test]
fn pinned_tier_walk_shares_walk_order_single_build_and_d1_fallback() {
    use ModelTier::{Junior, Senior};

    let with_pref = |kind: &'static str, model: Option<&'static str>| Side {
        preference: TierPreference {
            model: model.map(str::to_owned),
            family: Some(kind.to_owned()),
        },
        ..def("worker", kind, model, None)
    };

    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                tier: Some(Junior),
                ..launch_of(with_pref("claude", Some("sonnet")), Some(rt("pi")))
            };
            launch(&req, t, p)
        }),
        "pi/-/sonnet/junior",
        "exact-model preference on starting tier must beat list order on a model-client harness"
    );
    assert_eq!(
        World::default()
            .tiers("junior = []\nsenior = ['opus', 'sonnet']")
            .run(|t, p| {
                let req = Launch {
                    tier: Some(Senior),
                    ..launch_of(with_pref("claude", Some("sonnet")), Some(rt("claude")))
                };
                launch(&req, t, p)
            }),
        "claude/-/sonnet/senior",
        "exact-model preference on starting tier must beat list order on a single-provider harness"
    );

    assert_eq!(
        World::default()
            .tiers("senior = ['claude-sonnet-4-6', 'neon']")
            .run(|t, p| {
                let req = Launch {
                    tier: Some(Senior),
                    ..launch_of(with_pref("antigravity", None), Some(rt("antigravity")))
                };
                launch(&req, t, p)
            }),
        "antigravity/-/neon/senior",
        "family preference on a harness that keeps foreign-prefix models must prefer its own family over list order"
    );

    let tiers: TierConfig = toml::from_str("junior = ['sol', 'sonnet']").unwrap();
    let mut builds = 0usize;
    let mut seen_variants = Vec::new();
    let mut build = |_: &str, variant: Option<&'static Variant>, _: Option<&str>| {
        builds += 1;
        seen_variants.push(variant.map(|v| v.name));
        Ok(())
    };
    let mut unavailable =
        |_: &str, model: &str| (model == "sol").then_some(TierSkipReason::LoggedOut);
    let req = Launch {
        tier: Some(Junior),
        ..launch_of(with_pref("claude", None), Some(rt("opencode-mini")))
    };
    let (engine, ()) = launch(
        &req,
        &tiers,
        &mut Probe {
            build: &mut build,
            unavailable: &mut unavailable,
        },
    )
    .expect("pinned walk must skip unavailable sol and pick sonnet");
    assert_eq!(builds, 1, "pinned walk must build H once");
    assert_eq!(
        seen_variants,
        vec![Some("opencode-mini")],
        "pinned walk must build with the pinned harness variant"
    );
    assert_eq!(
        spell(&engine),
        "opencode/opencode-mini/sonnet/junior skip:sol"
    );

    assert_eq!(
        World::default()
            .unavailable("pi", "sol")
            .unavailable("pi", "sonnet")
            .unavailable("pi", "opus")
            .unavailable("pi", "astra")
            .unavailable("pi", "fable")
            .run(|t, p| {
                let req = Launch {
                    tier: Some(Junior),
                    ..launch_of(with_pref("claude", Some("sonnet")), Some(rt("pi")))
                };
                launch(&req, t, p)
            }),
        "pi/-/sonnet/junior",
        "every eligible entry unavailable must fall back to the first buildable eligible entry with an empty skip list"
    );

    let err = World::default()
        .tiers("senior = ['opus']\nprincipal = []")
        .run(|t, p| {
            let req = Launch {
                tier: Some(Senior),
                ..launch_of(with_pref("claude", None), Some(rt("codex")))
            };
            launch(&req, t, p)
        });
    assert!(
        err.starts_with("NoEligible:")
            && err.contains("--harness codex")
            && err.contains("--model")
            && err.contains("--tier"),
        "no eligible pinned entry must refuse naming harness, --model, and --tier: {err}"
    );
}

#[test]
fn pinned_tier_walk_skips_unowned_entries_across_build_and_pick() {
    use ModelTier::Junior;

    let with_pref = |kind: &'static str| Side {
        preference: TierPreference {
            model: None,
            family: Some(kind.to_owned()),
        },
        ..def("worker", kind, None, None)
    };

    let run_recording = |tiers_toml: &str, pref_kind: &'static str, harness: &str| {
        let tiers: TierConfig = toml::from_str(tiers_toml).unwrap();
        let mut built_models = Vec::new();
        let mut build = |kind: &str, _: Option<&'static Variant>, model: Option<&str>| {
            built_models.push((kind.to_owned(), model.map(str::to_owned)));
            Ok(())
        };
        let mut unavailable = |_: &str, _: &str| None;
        let req = Launch {
            tier: Some(Junior),
            ..launch_of(with_pref(pref_kind), Some(rt(harness)))
        };
        let result = launch(
            &req,
            &tiers,
            &mut Probe {
                build: &mut build,
                unavailable: &mut unavailable,
            },
        );
        (result, built_models)
    };

    let mixed = "junior = ['deepseek-v4.1-flash', 'gpt-5.4-mini', 'sonnet']\n\
                 senior = ['opus']\n\
                 principal = []";
    let (codex, codex_builds) = run_recording(mixed, "claude", "codex");
    let (codex_engine, ()) = codex.expect("codex picks gpt-5.4-mini");
    let codex_stamp = codex_engine.tier.as_ref().expect("tier stamp");

    let (pi, pi_builds) = run_recording(mixed, "claude", "pi");
    let (pi_engine, ()) = pi.expect("pi keeps unowned entry");

    let climb = "junior = ['deepseek-v4.1-flash']\n\
                 senior = ['opus']\n\
                 principal = []";
    let (claude_climb, climb_builds) = run_recording(climb, "claude", "claude");
    let (climb_engine, ()) = claude_climb.expect("claude climbs past unowned junior to opus");
    let climb_stamp = climb_engine.tier.as_ref().expect("climb tier stamp");

    let no_claude = "junior = ['deepseek-v4.1-flash']\n\
                     senior = ['gpt-5']\n\
                     principal = []";
    let (claude_refuse, refuse_builds) = run_recording(no_claude, "claude", "claude");

    let agy_tiers = "junior = ['deepseek-v4.1-flash', 'claude-sonnet-4-6']\n\
                     senior = []\n\
                     principal = []";
    let (agy, agy_builds) = run_recording(agy_tiers, "codex", "antigravity");
    let (agy_engine, ()) = agy.expect("antigravity skips unowned and keeps claude- prefix");

    let grok_tiers = "junior = ['deepseek-v4.1-flash', 'sonnet', 'grok-4.7']\n\
                      senior = []\n\
                      principal = []";
    let (grok, grok_builds) = run_recording(grok_tiers, "codex", "grok");
    let (grok_engine, ()) = grok.expect("grok skips unowned and picks grok- prefix");

    assert_eq!(
        (
            (
                spell(&codex_engine),
                codex_builds,
                codex_stamp.unbuildable.len()
            ),
            (spell(&pi_engine), pi_builds),
            (
                spell(&climb_engine),
                climb_builds,
                climb_stamp.unbuildable.len()
            ),
            (claude_refuse.is_err(), refuse_builds),
            (spell(&agy_engine), agy_builds),
            (spell(&grok_engine), grok_builds),
        ),
        (
            (
                "codex/-/gpt-5.4-mini/junior".to_owned(),
                vec![("codex".to_owned(), Some("gpt-5.4-mini".to_owned()))],
                0,
            ),
            (
                "pi/-/deepseek-v4.1-flash/junior".to_owned(),
                vec![("pi".to_owned(), Some("deepseek-v4.1-flash".to_owned()))],
            ),
            (
                "claude/-/opus/junior^senior".to_owned(),
                vec![("claude".to_owned(), Some("opus".to_owned()))],
                0,
            ),
            (true, vec![]),
            (
                "antigravity/-/claude-sonnet-4-6/junior".to_owned(),
                vec![(
                    "antigravity".to_owned(),
                    Some("claude-sonnet-4-6".to_owned())
                )],
            ),
            (
                "grok/-/grok-4.7/junior".to_owned(),
                vec![("grok".to_owned(), Some("grok-4.7".to_owned()))],
            ),
        ),
        "claude_refuse={claude_refuse:?}"
    );
    assert_eq!(
        claude_refuse.unwrap_err().to_string(),
        "--harness claude has no eligible model at tier junior or above; pass a claude `--model` \
         or `--tier`, or omit `--harness`"
    );

    let tiers: TierConfig = toml::from_str(
        "junior = ['deepseek-v4.1-flash', 'gpt-5.4-mini']\n\
         senior = []\n\
         principal = []",
    )
    .unwrap();
    let mut unbuildable_models = Vec::new();
    let mut fail_build =
        |_: &str, _: Option<&'static Variant>, model: Option<&str>| -> Result<(), DefinitionErr> {
            unbuildable_models.push(model.map(str::to_owned));
            Err(DefinitionErr {
                path: PathBuf::from("probe.md"),
                message: "unsupported tool".to_owned(),
                cause: DefinitionCause::Invalid,
            })
        };
    let mut unavailable = |_: &str, _: &str| None;
    let req = Launch {
        tier: Some(Junior),
        ..launch_of(with_pref("claude"), Some(rt("codex")))
    };
    let unbuildable_err = launch(
        &req,
        &tiers,
        &mut Probe {
            build: &mut fail_build,
            unavailable: &mut unavailable,
        },
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        unbuildable_models,
        vec![Some("gpt-5.4-mini".to_owned())],
        "unbuildable pinned harness probe must see the first eligible model and skip unowned entries"
    );
    assert_eq!(
        unbuildable_err,
        "--harness codex has no eligible model at tier junior or above; codex: unsupported tool; \
         pass a codex `--model` or `--tier`, or omit `--harness`"
    );
}

#[test]
fn resume_tier_uses_runs_tier_model_for_foreign_prefix_providers() {
    use ModelTier::{Intern, Junior};

    let selected = World::default()
        .tiers(
            "junior = ['deepseek-v4.1-flash', 'claude-sonnet-4-6']\n\
             senior = []\n\
             principal = []",
        )
        .run(|t, p| {
            let req = Resume {
                tier: Some(Junior),
                ..resume_of("antigravity", def("rev", "antigravity", None, None))
            };
            resume(&req, t, p)
        });
    assert_eq!(selected, "antigravity/-/claude-sonnet-4-6/junior");

    let missing = World::default()
        .tiers(
            "intern = ['deepseek-v4.1-flash']\n\
             junior = ['gpt-5.4-mini']\n\
             senior = ['claude-sonnet-4-6']\n\
             principal = []",
        )
        .run(|t, p| {
            let req = Resume {
                tier: Some(Junior),
                ..resume_of("antigravity", def("rev", "antigravity", None, None))
            };
            resume(&req, t, p)
        });
    assert_eq!(
        missing,
        "NoEligible: tier junior has no entry for antigravity; tiers carrying antigravity: senior"
    );

    let unowned_only = World::default()
        .tiers(
            "intern = ['deepseek-v4.1-flash']\n\
             junior = []\n\
             senior = []\n\
             principal = []",
        )
        .run(|t, p| {
            let req = Resume {
                tier: Some(Intern),
                ..resume_of("antigravity", def("rev", "antigravity", None, None))
            };
            resume(&req, t, p)
        });
    assert_eq!(
        unowned_only,
        "NoEligible: tier intern has no entry for antigravity; tiers carrying antigravity: none"
    );
}

#[test]
fn fresh_harness_without_model_refuses_with_structured_facts_and_tool_wording() {
    use HarnessTargetKind::{AgentProfile, BareHarness, SubagentProfile, TeamRole};
    use ModelTier::Senior;

    let run = |req: Launch<'_>| World::default().run(|t, p| launch(&req, t, p));

    let mut subagent_inherit = def("advisor", "", None, None);
    subagent_inherit.inherit_model = true;

    let mut pi_inherit = def("x", "pi", None, None);
    pi_inherit.inherit_model = true;

    let cases = [
        (
            "subagent profile with named provider model",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(
                    def("advisor", "antigravity", Some("neon"), None),
                    Some(rt("claude")),
                )
            }),
            "Harness: Subagent profile `advisor` runs `neon`, an Antigravity model; `harness` alone \
             does not change the model. Pass the `model` you want; it moves `advisor` to that \
             model's provider. Add `harness` only to run that model through another provider's \
             plan.",
        ),
        (
            "subagent profile with bracketed provider model",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(
                    def("advisor", "claude", Some("opus[1m]"), None),
                    Some(rt("codex")),
                )
            }),
            "Harness: Subagent profile `advisor` runs `opus[1m]`, a Claude model; `harness` alone \
             does not change the model. Pass the `model` you want; it moves `advisor` to that \
             model's provider. Add `harness` only to run that model through another provider's \
             plan.",
        ),
        (
            "subagent profile with unowned custom model",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(
                    def("advisor", "claude", Some("custom-model"), None),
                    Some(rt("codex")),
                )
            }),
            "Harness: Subagent profile `advisor` runs `custom-model`; `harness` alone does not \
             change the model. Pass the `model` you want; it moves `advisor` to that model's \
             provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "subagent profile on pi with named model",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(def("x", "pi", Some("opus"), None), Some(rt("claude")))
            }),
            "Harness: Subagent profile `x` runs `opus` on Pi, which keeps its own harness under \
             any model; `harness` alone does not change the model. Pass both `harness` and the \
             `model` you want.",
        ),
        (
            "subagent profile on opencode with tier",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(def("x", "opencode", None, Some(Senior)), Some(rt("claude")))
            }),
            "Harness: Subagent profile `x` runs the senior tier on Open Code, which keeps its own \
             harness under any model; `harness` alone does not change the model. Pass both \
             `harness` and the `model` you want.",
        ),
        (
            "subagent profile on pi with model: inherit",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(pi_inherit, Some(rt("claude")))
            }),
            "Harness: Subagent profile `x` inherits your model on Pi, which keeps its own harness \
             under any model; `harness` alone does not change the model. Pass both `harness` and \
             the `model` you want.",
        ),
        (
            "subagent profile on pi with no model",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(def("x", "pi", None, None), Some(rt("claude")))
            }),
            "Harness: Subagent profile `x` runs Pi's default model, and Pi keeps its own harness \
             under any model; `harness` alone does not change the model. Pass both `harness` and \
             the `model` you want.",
        ),
        (
            "subagent profile with model: inherit",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(subagent_inherit, Some(rt("claude")))
            }),
            "Harness: Subagent profile `advisor` inherits your model; `harness` alone does not \
             change the model. Pass the `model` you want; it moves `advisor` to that model's \
             provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "agent profile with configured tier",
            run(Launch {
                target_kind: AgentProfile,
                ..launch_of(
                    def("worker", "claude", None, Some(Senior)),
                    Some(rt("codex")),
                )
            }),
            "Harness: Agent profile `worker` runs the senior tier; `harness` alone does not \
             change the model. Pass the `model` you want; it moves `worker` to that model's \
             provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "agent profile with no model (provider default)",
            run(Launch {
                target_kind: AgentProfile,
                ..launch_of(def("worker", "claude", None, None), Some(rt("codex")))
            }),
            "Harness: Agent profile `worker` runs Claude's default model; `harness` alone does not \
             change the model. Pass the `model` you want; it moves `worker` to that model's \
             provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "agent profile with harness-base model",
            run(Launch {
                target_kind: AgentProfile,
                base_model: Some("sonnet"),
                ..launch_of(def("worker", "claude", None, None), Some(rt("codex")))
            }),
            "Harness: Agent profile `worker` runs `sonnet`, a Claude model; `harness` alone does \
             not change the model. Pass the `model` you want; it moves `worker` to that model's \
             provider. Add `harness` only to run that model through another provider's plan.",
        ),
        (
            "bare opencode with harness-base model",
            run(Launch {
                target_kind: BareHarness,
                base_model: Some("opus"),
                ..launch_of(Side::bare("opencode", "opencode", None), Some(rt("claude")))
            }),
            "Harness: `opencode` runs `opus` on Open Code, which keeps its own harness under any \
             model; `harness` alone does not change the model. Pass both `harness` and the `model` \
             you want.",
        ),
        (
            "team role with role model",
            run(Launch {
                target_kind: TeamRole,
                target_name: Some("dev.reviewer"),
                role: Some("astra"),
                ..launch_of(
                    def("worker", "claude", Some("sonnet"), None),
                    Some(rt("claude")),
                )
            }),
            "Harness: Team role `dev.reviewer` runs `astra`, a Codex model; `harness` alone does \
             not change the model. Pass the `model` you want; it moves `dev.reviewer` to that \
             model's provider. Add `harness` only to run that model through another provider's \
             plan.",
        ),
        (
            "bare harness without profile file",
            run(Launch {
                target_kind: BareHarness,
                ..launch_of(Side::bare("claude", "claude", None), Some(rt("codex")))
            }),
            "Harness: `claude` runs Claude's default model; `harness` alone does not change the \
             model. Pass both `harness` and the `model` you want.",
        ),
        (
            "explicit incompatible model",
            run(Launch {
                model: Some("neon"),
                ..launch_of(def("advisor", "claude", None, None), Some(rt("claude")))
            }),
            "Harness: `neon` is an Antigravity model, and harness `claude` cannot run it; pass a \
             Claude `model` or drop `harness`.",
        ),
        (
            "explicit incompatible bracketed model",
            run(Launch {
                model: Some("opus[1m]"),
                ..launch_of(def("advisor", "claude", None, None), Some(rt("codex")))
            }),
            "Harness: `opus[1m]` is a Claude model, and harness `codex` cannot run it; pass a \
             Codex `model` or drop `harness`.",
        ),
        (
            "no-model harness pin alone (droid)",
            run(Launch {
                target_kind: AgentProfile,
                ..launch_of(
                    def("worker", "claude", Some("opus"), None),
                    Some(rt("droid")),
                )
            }),
            "Harness: Harness `droid` takes no model, so `harness` cannot pin it; launch `droid` \
             by name instead.",
        ),
        (
            "no-model harness pin with incompatible model (droid)",
            run(Launch {
                model: Some("opus"),
                ..launch_of(def("worker", "claude", None, None), Some(rt("droid")))
            }),
            "Harness: Harness `droid` takes no model, so `harness` cannot pin it; launch `droid` \
             by name instead.",
        ),
        (
            "no-model harness pin with unowned model (droid)",
            run(Launch {
                model: Some("custom"),
                ..launch_of(def("worker", "claude", None, None), Some(rt("droid")))
            }),
            "Harness: Harness `droid` takes no model, so `harness` cannot pin it; launch `droid` \
             by name instead.",
        ),
        (
            "no-model harness pin with tier (droid)",
            run(Launch {
                tier: Some(Senior),
                ..launch_of(def("worker", "claude", None, None), Some(rt("droid")))
            }),
            "Harness: Harness `droid` takes no model, so `harness` cannot pin it; launch `droid` \
             by name instead.",
        ),
        (
            "no-model harness pin alone (deepseek)",
            run(Launch {
                target_kind: SubagentProfile,
                ..launch_of(
                    def("advisor", "claude", Some("opus"), None),
                    Some(rt("deepseek")),
                )
            }),
            "Harness: Harness `deepseek` takes no model, so `harness` cannot pin it; launch \
             `deepseek` by name instead.",
        ),
        (
            "no-model harness pin with model (deepseek)",
            run(Launch {
                model: Some("deepseek-v4-pro"),
                ..launch_of(def("worker", "claude", None, None), Some(rt("deepseek")))
            }),
            "Harness: Harness `deepseek` takes no model, so `harness` cannot pin it; launch \
             `deepseek` by name instead.",
        ),
    ];

    let actual: Vec<(&str, String)> = cases
        .iter()
        .map(|(name, got, _)| (*name, got.clone()))
        .collect();
    let expected: Vec<(&str, String)> = cases
        .iter()
        .map(|(name, _, want)| (*name, (*want).to_owned()))
        .collect();
    assert_eq!(actual, expected);

    assert_eq!(
        run(launch_of(Side::bare("droid", "droid", None), None)),
        "droid/-/base/-",
        "by-name bare launch of a no-model harness must succeed"
    );
    assert_eq!(
        run(launch_of(def("runner", "droid", None, None), None)),
        "droid/-/base/-",
        "by-name profile launch of a no-model harness must succeed"
    );
    assert_eq!(
        World::default().run(|t, p| resume(
            &Resume {
                session: "droid",
                l: Side::bare("droid", "droid", None),
                harness: Some(rt("droid")),
                model: None,
                tier: None,
                recorded: Some(None),
                stamp: None,
            },
            t,
            p,
        )),
        "droid/-/unset/-",
        "same-kind resume of a no-model harness must succeed"
    );

    let plain = HarnessRefusal::NeedsModelPlain {
        harness: rt("claude"),
    };
    assert_eq!(
        plain.to_string(),
        "Harness `claude` alone does not change the model; pass the `model` you want with it, \
         or drop `harness`.",
        "plain fallback must render tool wording when definition lookup fails"
    );

    let cli_with_tier = HarnessRefusalSurface {
        harness: "`--harness`",
        model: "`--model`",
        tier: Some("`--tier`"),
    };
    let cli_no_tier = HarnessRefusalSurface {
        harness: "`--harness`",
        model: "`--model`",
        tier: None,
    };
    assert_eq!(
        plain.render(cli_with_tier),
        "Harness `claude` alone does not change the model; pass the `--model` or `--tier` you \
         want with it, or drop `--harness`.",
        "CLI surface with --tier must render tier option"
    );
    assert_eq!(
        plain.render(cli_no_tier),
        "Harness `claude` alone does not change the model; pass the `--model` you want with it, \
         or drop `--harness`.",
        "CLI surface without --tier must omit tier option"
    );

    let mut profile_refusal = HarnessRefusal::NeedsModel {
        harness: rt("codex"),
        target_kind: HarnessTargetKind::Profile,
        target_name: "advisor".to_owned(),
        runtime_kind: "antigravity".to_owned(),
        moves_with_model: true,
        model: HarnessTargetModel::Named {
            model: "neon".to_owned(),
            provider_kind: Some("antigravity"),
        },
    };
    assert!(
        profile_refusal
            .to_string()
            .starts_with("Profile `advisor` runs `neon`"),
        "unscoped profile refusal must render generic Profile subject"
    );
    profile_refusal.apply_scope(crate::config::effective::ProfileScope::Subagents);
    assert!(
        profile_refusal
            .to_string()
            .starts_with("Subagent profile `advisor` runs `neon`"),
        "apply_scope(Subagents) must refine Profile refusal to Subagent profile"
    );
}

#[test]
fn harness_refusal_render_escapes_control_and_bidi_chars_while_keeping_facts_raw() {
    let raw_name = "evil\n\u{1b}[2K\u{202e}name";
    let raw_model = "custom\r\n\u{1b}[31m\u{202e}id";
    let raw_incompat = "claude-\n\u{1b}[2K\u{202e}bad";

    let cli_surface = HarnessRefusalSurface {
        harness: "`--harness`",
        model: "`--model`",
        tier: Some("`--tier`"),
    };

    let needs_default = HarnessRefusal::NeedsModel {
        harness: rt("codex"),
        target_kind: HarnessTargetKind::TeamRole,
        target_name: raw_name.to_owned(),
        runtime_kind: "claude".to_owned(),
        moves_with_model: true,
        model: HarnessTargetModel::Named {
            model: raw_model.to_owned(),
            provider_kind: None,
        },
    };
    let needs_pi = HarnessRefusal::NeedsModel {
        harness: rt("codex"),
        target_kind: HarnessTargetKind::AgentProfile,
        target_name: raw_name.to_owned(),
        runtime_kind: "pi".to_owned(),
        moves_with_model: false,
        model: HarnessTargetModel::Named {
            model: raw_model.to_owned(),
            provider_kind: None,
        },
    };
    let incompat = HarnessRefusal::IncompatibleModel {
        harness: rt("codex"),
        model: raw_incompat.to_owned(),
        model_kind: "claude",
    };

    if let HarnessRefusal::NeedsModel {
        target_name,
        model: HarnessTargetModel::Named { model, .. },
        ..
    } = &needs_default
    {
        assert_eq!(
            target_name, raw_name,
            "structured target_name must stay raw"
        );
        assert_eq!(
            model, raw_model,
            "structured NeedsModel model must stay raw"
        );
    } else {
        panic!("expected NeedsModel");
    }
    if let HarnessRefusal::IncompatibleModel { model, .. } = &incompat {
        assert_eq!(
            model, raw_incompat,
            "structured IncompatibleModel model must stay raw"
        );
    } else {
        panic!("expected IncompatibleModel");
    }

    for (label, refusal) in [
        ("needs_default", &needs_default),
        ("needs_pi", &needs_pi),
        ("incompat", &incompat),
    ] {
        for rendered in [refusal.to_string(), refusal.render(cli_surface)] {
            assert!(
                !rendered.contains('\n')
                    && !rendered.contains('\r')
                    && !rendered.contains('\u{1b}')
                    && !rendered.contains('\u{202e}'),
                "{label}: raw control/bidi leaked into rendered output: {rendered:?}"
            );
            assert!(
                rendered.contains("\\u{1b}") && rendered.contains("\\u{202e}"),
                "{label}: expected escaped control/bidi markers: {rendered:?}"
            );
        }
    }
}

#[test]
fn check_bare_harness_refuses_pin_and_missing_model_and_accepts_model_or_tier() {
    let codex = rt("codex");
    let droid = rt("droid");

    let models = crate::config::models::ModelsConfig::default();
    let agent_target = || HarnessTarget {
        kind: HarnessTargetKind::AgentProfile,
        name: "brainstormer",
        runtime_kind: "claude",
        file_backed: true,
        model: HarnessTargetModel::from_configured(Some("opus"), None, &models),
    };
    assert_eq!(
        HarnessRefusal::check_bare_harness(codex, None, None, Some(agent_target())),
        Err(HarnessRefusal::NeedsModel {
            harness: codex,
            target_kind: HarnessTargetKind::AgentProfile,
            target_name: "brainstormer".to_owned(),
            runtime_kind: "claude".to_owned(),
            moves_with_model: true,
            model: HarnessTargetModel::Named {
                model: "opus".to_owned(),
                provider_kind: Some("claude"),
            },
        })
    );
    assert_eq!(
        HarnessRefusal::check_bare_harness(codex, Some("   "), None, Some(agent_target())),
        HarnessRefusal::check_bare_harness(codex, None, None, Some(agent_target()))
    );
    assert_eq!(
        HarnessRefusal::check_bare_harness(codex, None, None, None),
        Err(HarnessRefusal::NeedsModelPlain { harness: codex })
    );
    assert_eq!(
        HarnessRefusal::check_bare_harness(
            codex,
            None,
            None,
            Some(HarnessTarget {
                kind: HarnessTargetKind::AgentProfile,
                name: "pi-worker",
                runtime_kind: "pi",
                file_backed: true,
                model: HarnessTargetModel::from_configured(
                    Some("opus"),
                    Some(ModelTier::Senior),
                    &models,
                ),
            }),
        ),
        Err(HarnessRefusal::NeedsModel {
            harness: codex,
            target_kind: HarnessTargetKind::AgentProfile,
            target_name: "pi-worker".to_owned(),
            runtime_kind: "pi".to_owned(),
            moves_with_model: false,
            model: HarnessTargetModel::Tier(ModelTier::Senior),
        })
    );
    assert_eq!(
        HarnessTargetModel::from_configured(Some(INHERIT_MODEL), Some(ModelTier::Senior), &models),
        HarnessTargetModel::Inherit
    );
    assert_eq!(
        HarnessTargetModel::from_configured(Some("   "), None, &models),
        HarnessTargetModel::ProviderDefault
    );
    assert_eq!(
        HarnessRefusal::check_bare_harness(codex, Some("astra"), None, Some(agent_target())),
        Ok(())
    );
    assert_eq!(
        HarnessRefusal::check_bare_harness(
            codex,
            None,
            Some(ModelTier::Senior),
            Some(agent_target())
        ),
        Ok(())
    );
    assert_eq!(
        HarnessRefusal::check_bare_harness(droid, Some("opus"), None, Some(agent_target())),
        Err(HarnessRefusal::NoModelSupport { harness: droid })
    );
    assert_eq!(
        HarnessRefusal::check_bare_harness(droid, None, None, None),
        Err(HarnessRefusal::NoModelSupport { harness: droid })
    );
}

#[test]
fn pick_tier_keeps_first_blocked_dependency_and_into_definition_err_preserves_it() {
    let first_dep = DefinitionCause::DependsOnFailed {
        name: "first_dep".to_owned(),
        subagent: false,
    };
    let second_dep = DefinitionCause::DependsOnFailed {
        name: "second_dep".to_owned(),
        subagent: true,
    };
    let tiers = World::default()
        .tiers("senior = [\"opus\", \"astra\"]")
        .tiers;

    let run = |preference: TierPreference,
               causes: BTreeMap<&'static str, DefinitionCause>|
     -> EngineErr {
        let mut build = |kind: &str, _: Option<&'static Variant>, _: Option<&str>| {
            let cause = causes
                .get(kind)
                .cloned()
                .expect("test probe only visits broken kinds");
            Err::<(), _>(DefinitionErr {
                path: PathBuf::from("probe.md"),
                message: format!("{kind} does not build"),
                cause,
            })
        };
        let mut unavailable = |_: &str, _: &str| None;
        let mut probe = Probe {
            build: &mut build,
            unavailable: &mut unavailable,
        };
        file(
            &lines("", None),
            Some(ModelTier::Senior),
            &preference,
            &tiers,
            &mut probe,
        )
        .expect_err("all senior kinds fail to build")
    };

    let both_failed =
        BTreeMap::from([("claude", first_dep.clone()), ("codex", second_dep.clone())]);

    let table_order_err = run(prefer(None), both_failed.clone());
    assert!(
        matches!(
            &table_order_err,
            EngineErr::NoEligible {
                blocked: Some(cause),
                ..
            } if *cause == first_dep
        ),
        "walk order claude-then-codex must record the first blocked dependency, got {table_order_err:?}"
    );
    let table_def_err = table_order_err.into_definition_err(Path::new("agent.md"));
    assert_eq!(table_def_err.path, PathBuf::from("agent.md"));
    assert_eq!(
        table_def_err.cause, first_dep,
        "into_definition_err must preserve NoEligible.blocked as DefinitionErr.cause"
    );

    let preferred_codex_err = run(prefer(Some("codex")), both_failed);
    assert!(
        matches!(
            &preferred_codex_err,
            EngineErr::NoEligible {
                blocked: Some(cause),
                ..
            } if *cause == second_dep
        ),
        "walk order codex-then-claude must record codex's blocked dependency first, got {preferred_codex_err:?}"
    );
    assert_eq!(
        preferred_codex_err
            .into_definition_err(Path::new("agent.md"))
            .cause,
        second_dep,
        "into_definition_err must preserve the walk's first blocked dependency"
    );

    let invalid_only_err = run(
        prefer(None),
        BTreeMap::from([
            ("claude", DefinitionCause::Invalid),
            ("codex", DefinitionCause::Invalid),
        ]),
    );
    assert!(
        matches!(
            &invalid_only_err,
            EngineErr::NoEligible { blocked: None, .. }
        ),
        "non-dependency exclusions must leave blocked empty, got {invalid_only_err:?}"
    );
    assert_eq!(
        invalid_only_err
            .into_definition_err(Path::new("agent.md"))
            .cause,
        DefinitionCause::Invalid
    );
}

#[test]
fn tier_builds_probes_each_kind_once_with_its_first_entry_model() {
    let tiers = World::default().tiers;

    let mut native_calls = Vec::new();
    let mut native_build = |kind: &str,
                            _: Option<&'static Variant>,
                            model: Option<&str>|
     -> Result<String, DefinitionErr> {
        native_calls.push((kind.to_owned(), model.map(str::to_owned)));
        Ok(format!("{kind}:{}", model.unwrap_or("-")))
    };
    let mut unavailable = |_: &str, _: &str| None;
    let (built, exclusions) = tier_builds(
        &tiers,
        ModelTier::Intern,
        &prefer(None),
        ("", None),
        None,
        &mut Probe {
            build: &mut native_build,
            unavailable: &mut unavailable,
        },
    );
    assert_eq!(
        native_calls,
        vec![
            ("codex".to_owned(), Some("luna".to_owned())),
            ("claude".to_owned(), Some("haiku".to_owned())),
        ],
        "unpinned tier_builds must build each kind once under its first entry's model"
    );
    assert_eq!(built.get("codex").map(String::as_str), Some("codex:luna"));
    assert_eq!(
        built.get("claude").map(String::as_str),
        Some("claude:haiku")
    );
    assert!(exclusions.is_empty());

    let mut excluded_calls = Vec::new();
    let mut excluded_build = |kind: &str,
                              _: Option<&'static Variant>,
                              model: Option<&str>|
     -> Result<(), DefinitionErr> {
        excluded_calls.push((kind.to_owned(), model.map(str::to_owned)));
        if kind == "codex" {
            Err(DefinitionErr {
                path: PathBuf::from("probe.md"),
                message: "codex failed".to_owned(),
                cause: DefinitionCause::Invalid,
            })
        } else {
            Ok(())
        }
    };
    let (built, exclusions) = tier_builds(
        &tiers,
        ModelTier::Intern,
        &prefer(None),
        ("", None),
        None,
        &mut Probe {
            build: &mut excluded_build,
            unavailable: &mut unavailable,
        },
    );
    assert_eq!(
        excluded_calls,
        vec![
            ("codex".to_owned(), Some("luna".to_owned())),
            ("claude".to_owned(), Some("haiku".to_owned())),
        ],
        "excluded kind must not be probed again on higher tier rows"
    );
    assert!(built.contains_key("claude"));
    assert!(exclusions.contains_key("codex"));

    let mut client_calls = Vec::new();
    let mut client_build = |kind: &str,
                            _: Option<&'static Variant>,
                            model: Option<&str>|
     -> Result<(), DefinitionErr> {
        client_calls.push((kind.to_owned(), model.map(str::to_owned)));
        Ok(())
    };
    let (client_built, client_exclusions) = tier_builds(
        &tiers,
        ModelTier::Intern,
        &prefer(Some("opencode")),
        ("opencode", mini()),
        None,
        &mut Probe {
            build: &mut client_build,
            unavailable: &mut unavailable,
        },
    );
    assert_eq!(
        client_calls,
        vec![("opencode".to_owned(), None)],
        "multi-provider family must build that one engine once without a pinned model"
    );
    assert!(client_built.contains_key("opencode"));
    assert!(client_exclusions.is_empty());

    let mut pinned_calls = Vec::new();
    let mut pinned_build = |kind: &str,
                            _: Option<&'static Variant>,
                            model: Option<&str>|
     -> Result<(), DefinitionErr> {
        pinned_calls.push((kind.to_owned(), model.map(str::to_owned)));
        Ok(())
    };
    let (pinned_built, pinned_exclusions) = tier_builds(
        &tiers,
        ModelTier::Intern,
        &prefer(None),
        ("pi", None),
        Some(rt("pi")),
        &mut Probe {
            build: &mut pinned_build,
            unavailable: &mut unavailable,
        },
    );
    assert_eq!(
        pinned_calls,
        vec![("pi".to_owned(), Some("luna".to_owned()))],
        "pinned harness must build once under its first runs_tier_model-eligible entry"
    );
    assert!(pinned_built.contains_key("pi"));
    assert!(pinned_exclusions.is_empty());
}
