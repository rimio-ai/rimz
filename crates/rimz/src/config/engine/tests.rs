use std::collections::BTreeMap;
use std::path::PathBuf;

use super::*;

/// What a probe is told: the kinds whose build fails and why, and the models that cannot take a
/// launch.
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

    /// Runs one entry and spells its outcome: `kind/variant/model/tier`, where the model is
    /// `base` for one the harness base fills and `unset` for none, and the tier carries the row it
    /// climbed to, the models it skipped and the entries that did not build; or the error's
    /// variant and message.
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
        EngineErr::DependsOnFailed(_) => "DependsOnFailed",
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

/// A definition file on `kind` that writes `model` or `tier`.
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
        file: true,
    }
}

fn launch_of<'a>(l: Side<'a>, harness: Option<agents::Runtime>) -> Launch<'a> {
    Launch {
        l,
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

/// Every row is a form and its inputs against the engine it must get. The default table:
/// intern luna (codex) and haiku, junior sol (codex) and sonnet, senior opus and astra (codex),
/// principal fable; claude owns the rest, and opencode runs every provider's models.
#[test]
fn each_entry_chooses_kind_model_tier_and_variant_by_one_rule() {
    use ModelTier::{Intern, Junior, Principal, Senior};
    let world = World::default;
    let senior_stamp = stamp(Senior, "astra");
    let rows: Vec<(&str, String, &str)> = vec![
        // A definition file's own engine.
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
        // A fresh launch: L, X and the flags.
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
            "Conflict: --harness codex cannot run model `opus` (claude); pass a codex `--model` or `--tier`, or omit `--harness`",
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
            "launch: a role's model harness cannot run refuses",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    ..launch_of(def("rev", "codex", None, None), Some(rt("claude")))
                };
                launch(&req, t, p)
            }),
            "Conflict: --harness claude cannot run model `astra` (codex); pass a claude `--model` or `--tier`, or omit `--harness`",
        ),
        (
            "launch: a role's model under same-kind harness of L's kind still refuses if incompatible",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    ..launch_of(def("lead", "claude", None, None), Some(rt("claude")))
                };
                launch(&req, t, p)
            }),
            "Conflict: --harness claude cannot run model `astra` (codex); pass a claude `--model` or `--tier`, or omit `--harness`",
        ),
        (
            "launch: a role's model under harness of the kind it moves to stays",
            world().run(|t, p| {
                let req = Launch {
                    role: Some("astra"),
                    ..launch_of(def("lead", "claude", None, None), Some(rt("codex")))
                };
                launch(&req, t, p)
            }),
            "codex/-/astra/-",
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
            "launch: a harness that cannot run L's model refuses",
            world().run(|t, p| {
                let req = launch_of(
                    def("rev", "claude", Some("sonnet"), None),
                    Some(rt("codex")),
                );
                launch(&req, t, p)
            }),
            "Conflict: --harness codex cannot run model `sonnet` (claude); pass a codex `--model` or `--tier`, or omit `--harness`",
        ),
        (
            "launch: a model-client harness keeps L's model",
            world().run(|t, p| {
                let req = launch_of(
                    def("rev", "claude", Some("sonnet"), None),
                    Some(rt("opencode")),
                );
                launch(&req, t, p)
            }),
            "opencode/-/sonnet/-",
        ),
        (
            "launch: L's tier walks under harness's eligible entries",
            world().run(|t, p| {
                let req = launch_of(def("rev", "codex", None, Some(Senior)), Some(rt("claude")));
                launch(&req, t, p)
            }),
            "claude/-/opus/senior",
        ),
        (
            "launch: the variant is harness's when harness is given",
            world().run(|t, p| {
                let l = Side {
                    variant: mini(),
                    ..def("rev", "opencode", None, None)
                };
                launch(&launch_of(l, Some(rt("opencode"))), t, p)
            }),
            "opencode/-/base/-",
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
                    let req = launch_of(def("rev", "claude", None, None), Some(rt("codex")));
                    launch(&req, t, p)
                }),
            "Unbuildable: codex does not build",
        ),
        // A resume, held to the session's kind.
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
        file: true,
    };
    let claude_parent = ParentEngine::Resolved {
        kind: "claude".to_owned(),
        model: Some("claude-opus-4-8".to_owned()),
        identity: Some("claude-opus-4-8".to_owned()),
    };
    let claude_no_model = ParentEngine::Resolved {
        kind: "claude".to_owned(),
        model: None,
        identity: None,
    };
    let pi_claude_model = ParentEngine::Resolved {
        kind: "pi".to_owned(),
        model: Some("anthropic/claude-opus-4-6".to_owned()),
        identity: Some("claude-opus-4-6".to_owned()),
    };
    let unsupported_parent = ParentEngine::Unsupported {
        kind: "antigravity".to_owned(),
        reason: "`model: inherit` is not supported for antigravity parents; pass `model` at launch"
            .to_owned(),
    };

    // Rule 1: kindless inherit takes parent's kind and current model.
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "claude/-/claude-opus-4-8/-"
    );
    // Plan bullet 4: Pi parent on a Claude model stays on Pi, never moves to Claude.
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&pi_claude_model),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "pi/-/anthropic/claude-opus-4-6/-"
    );
    // Rule 2: pinned same-kind inherit takes parent's current model.
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                ..launch_of(inherit_side("pinned", "claude"), None)
            };
            launch(&req, t, p)
        }),
        "claude/-/claude-opus-4-8/-"
    );
    // Rule 3: parent with no model runs on parent's kind with Model::FromBase.
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_no_model),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "claude/-/base/-"
    );
    // Rule 4: pinned mismatched kind refuses.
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
        "{mismatch}"
    );
    // Rule 4: launch-time --harness that cannot run parent's model refuses; model-client accepts.
    let harness_mismatch = World::default().run(|t, p| {
        let req = Launch {
            parent: Some(&claude_parent),
            ..launch_of(inherit_side("general", ""), Some(rt("codex")))
        };
        launch(&req, t, p)
    });
    assert!(
        harness_mismatch.starts_with("Conflict:")
            && harness_mismatch.contains("--harness codex")
            && harness_mismatch.contains("claude-opus-4-8"),
        "{harness_mismatch}"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                ..launch_of(inherit_side("general", ""), Some(rt("pi")))
            };
            launch(&req, t, p)
        }),
        "pi/-/claude-opus-4-8/-"
    );
    // Rule 5: explicit launch-time --model wins over inherit.
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                parent: Some(&claude_parent),
                model: Some("gpt-5.5"),
                ..launch_of(inherit_side("general", ""), None)
            };
            launch(&req, t, p)
        }),
        "codex/-/gpt-5.5/-"
    );
    // Rule 6: no parent with pinned agent runs on that kind with Model::FromBase.
    assert_eq!(
        World::default().run(|t, p| {
            let req = launch_of(inherit_side("pinned", "claude"), None);
            launch(&req, t, p)
        }),
        "claude/-/base/-"
    );
    // Rule 6: no parent with kindless profile refuses unless --harness or --model given.
    let no_parent = World::default().run(|t, p| {
        let req = launch_of(inherit_side("general", ""), None);
        launch(&req, t, p)
    });
    assert!(
        no_parent.starts_with("Conflict:")
            && no_parent.contains("--harness")
            && no_parent.contains("--model"),
        "{no_parent}"
    );
    assert_eq!(
        World::default().run(|t, p| {
            let req = launch_of(inherit_side("general", ""), Some(rt("claude")));
            launch(&req, t, p)
        }),
        "claude/-/base/-"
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
    // Rule 10: unsupported parent kind refuses.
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
        "{unsupported}"
    );
    // Rule 11: launch-time --model inherit refuses.
    let flag_inherit = check_flags(None, Some("inherit"), None)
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

    // Exact-model preference on starting tier beats list order on both a model-client harness
    // (`pi` runs both `sol` and `sonnet`) and a single-provider harness (`claude` runs both
    // `opus` and `sonnet`).
    assert_eq!(
        World::default().run(|t, p| {
            let req = Launch {
                tier: Some(Junior),
                ..launch_of(with_pref("claude", Some("sonnet")), Some(rt("pi")))
            };
            launch(&req, t, p)
        }),
        "pi/-/sonnet/junior"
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
        "claude/-/sonnet/senior"
    );

    // Family preference on a non-client harness that keeps foreign-prefix models (`antigravity`
    // runs both `claude-sonnet-4-6` and `neon`) prefers its own family over list order.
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
        "antigravity/-/neon/senior"
    );

    // A pinned walk builds H once with H's variant, even when it skips an unavailable entry.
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
    assert_eq!(seen_variants, vec![Some("opencode-mini")]);
    assert_eq!(
        spell(&engine),
        "opencode/opencode-mini/sonnet/junior skip:sol"
    );

    // D1: every eligible entry unavailable falls back to the first buildable eligible entry
    // in shared order with an empty skip list.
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
        "pi/-/sonnet/junior"
    );

    // None eligible refuses naming H, --model, and --tier.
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
        "{err}"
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
        ),
        "claude_refuse={claude_refuse:?}"
    );
    assert_eq!(
        claude_refuse.unwrap_err().to_string(),
        "--harness claude has no eligible model at tier junior or above; pass a claude `--model` \
         or `--tier`, or omit `--harness`"
    );

    // When the pinned harness is unbuildable, Probe::build sees the first eligible model
    // (`gpt-5.4-mini`) and never the skipped unowned entry (`deepseek-v4.1-flash`).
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
    assert_eq!(unbuildable_models, vec![Some("gpt-5.4-mini".to_owned())]);
    assert_eq!(
        unbuildable_err,
        "--harness codex has no eligible model at tier junior or above; codex: unsupported tool; \
         pass a codex `--model` or `--tier`, or omit `--harness`"
    );
}
