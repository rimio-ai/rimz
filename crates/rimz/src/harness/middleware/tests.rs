use std::cell::Cell;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;

use super::*;

fn write_file(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn stems(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn sample_fields(req: &SeatRequest) -> PlanFields {
    PlanFields {
        kind: "claude".to_owned(),
        harness: req
            .harness
            .map_or_else(|| "claude".to_owned(), |runtime| runtime.name().to_owned()),
        model: req.model.clone().or_else(|| Some("sonnet".to_owned())),
        tier: None,
        account: req
            .account
            .as_ref()
            .map_or_else(|| "default".to_owned(), ToString::to_string),
        mode: Some("ask".to_owned()),
        isolation: "none".to_owned(),
        budget: req.budget.map(|spec| format!("${}", spec.cap_usd)),
        readiness: PlanReadiness::Yes,
        passes: Vec::new(),
        read_at: Some("2026-12-13T12:00:00Z".to_owned()),
    }
}

fn sample_ctx() -> Value {
    json!({
        "origin": "typed",
        "loop": null,
        "workflow": null,
        "caller": null,
        "launch": {
            "cwd": "/tmp/work",
            "checkout": "/tmp/work",
            "worktree": null,
            "team": null,
            "seats": [{ "request": { "profile": "claude" }, "plan": null }]
        },
        "seat": { "index": 0, "role": null, "prompt": null },
        "now": "2026-12-13T12:00:00Z"
    })
}

fn ok_next(req: &SeatRequest) -> Result<ResolvedPlan<String>, String> {
    Ok(ResolvedPlan {
        fields: sample_fields(req),
        handle: format!(
            "{}:{}",
            req.model.as_deref().unwrap_or("default"),
            req.account
                .as_ref()
                .map_or("default", |login| login.as_str())
        ),
    })
}

#[test]
fn empty_chain_reads_no_files_and_forwards_outcome() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_dir = tmp.path().join("does-not-exist");
    let chain = Chain::load(&missing_dir, &[]).unwrap();
    assert!(chain.is_empty());

    let base = SeatRequest::for_profile("claude");
    let non_send_handle = Rc::new(Cell::new(7usize));
    let eval = chain.evaluate(&base, &sample_ctx(), &mut (), |req| {
        non_send_handle.set(non_send_handle.get() + 1);
        Ok::<_, String>(ResolvedPlan {
            fields: sample_fields(req),
            handle: Rc::clone(&non_send_handle),
        })
    });
    let outcome = eval.outcome.unwrap();
    let EvalOutcome::Plan(plan) = outcome else {
        panic!("expected plan, got {outcome:?}");
    };
    assert_eq!(plan.handle.get(), 8);
    assert_eq!(plan.request, base);
    assert!(plan.notes.is_empty());
    assert!(eval.trace.logs.is_empty());

    let refused = chain
        .evaluate(&base, &sample_ctx(), &mut (), |_| {
            Err::<ResolvedPlan<()>, _>("resolver refused")
        })
        .outcome
        .unwrap();
    let EvalOutcome::Refusal(refusal) = refused else {
        panic!("expected refusal, got {refused:?}");
    };
    assert_eq!(refusal.error, "resolver refused");
    assert!(refusal.changes.is_empty());
    assert_eq!(refusal.request, base);
}

#[test]
fn chain_order_is_outermost_first() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "outer.js",
        r#"
        export default function (req, ctx, next) {
            log("outer-before");
            const plan = next({ ...req, model: (req.model || "") + "outer->" });
            log("outer-after");
            return note(plan, "outer");
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner.js",
        r#"
        export default function (req, ctx, next) {
            log("inner-before");
            const plan = next({ ...req, model: (req.model || "") + "inner" });
            log("inner-after");
            return note(plan, "inner");
        }
        "#,
    );

    let chain = Chain::load(tmp.path(), &stems(&["outer", "inner"])).unwrap();
    let base = SeatRequest::for_profile("claude");
    let eval = chain.evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let outcome = eval.outcome.unwrap();
    let EvalOutcome::Plan(plan) = outcome else {
        panic!("expected plan, got {outcome:?}");
    };
    assert_eq!(plan.request.model.as_deref(), Some("outer->inner"));
    assert_eq!(plan.notes, vec!["inner", "outer"]);
    let messages: Vec<&str> = eval
        .trace
        .logs
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(
        messages,
        vec!["outer-before", "inner-before", "inner-after", "outer-after"]
    );
    assert_eq!(eval.trace.logs[0].stem, "outer");
    assert_eq!(eval.trace.logs[1].stem, "inner");
}

#[test]
fn helpers_and_frozen_plan_shape_work() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "inspect.js",
        r#"
        export default function (req, ctx, next) {
            if (!Object.isFrozen(req)) throw new Error("req not frozen");
            if (!Object.isFrozen(ctx) || !Object.isFrozen(ctx.launch) || !Object.isFrozen(ctx.launch.seats[0])) {
                throw new Error("ctx not deeply frozen");
            }
            if ("model" in req) throw new Error("unset req field must be absent");
            const plan = next({ ...req, model: "opus", effort: "high", fast: true, maxTurns: 6 });
            if (!Object.isFrozen(plan) || !Object.isFrozen(plan.request) || !Object.isFrozen(plan.notes) || !Object.isFrozen(plan.passes)) {
                throw new Error("plan not deeply frozen");
            }
            if ("reason" in plan) throw new Error("reason must be absent when ready is yes");
            if (plan.ready !== "yes") throw new Error("unexpected ready: " + plan.ready);
            if (plan.passes.length !== 2) throw new Error("expected 2 passes");
            if ("error" in plan.passes[0]) throw new Error("non-unbuildable pass must omit error");
            if (plan.passes[1].reason !== "unbuildable" || plan.passes[1].error !== "missing binary") {
                throw new Error("bad unbuildable pass");
            }
            const noted = note(plan, "picked opus");
            if (plan.notes.length !== 0) throw new Error("note mutated original plan");
            if (noted.notes.length !== 1 || noted.notes[0] !== "picked opus") {
                throw new Error("note missing on returned plan");
            }
            log("picked", noted.model, { fast: noted.request.fast });
            return noted;
        }
        "#,
    );

    let chain = Chain::load(tmp.path(), &stems(&["inspect"])).unwrap();
    let base = SeatRequest::for_profile("claude");
    let eval = chain.evaluate(&base, &sample_ctx(), &mut (), |req| {
        let mut fields = sample_fields(req);
        fields.passes = vec![
            PlanPass {
                model: "haiku".to_owned(),
                reason: PlanPassReason::Unavailable(PlanUnavailableReason::Exhausted),
            },
            PlanPass {
                model: "broken".to_owned(),
                reason: PlanPassReason::Unbuildable {
                    error: "missing binary".to_owned(),
                },
            },
        ];
        Ok::<_, String>(ResolvedPlan {
            fields,
            handle: "ok".to_owned(),
        })
    });
    let outcome = eval.outcome.unwrap();
    let EvalOutcome::Plan(plan) = outcome else {
        panic!("expected plan, got {outcome:?}");
    };
    assert_eq!(plan.request.model.as_deref(), Some("opus"));
    assert_eq!(plan.request.effort.as_deref(), Some("high"));
    assert_eq!(plan.request.fast, Some(true));
    assert_eq!(plan.request.max_turns, Some(6));
    assert_eq!(plan.notes, vec!["picked opus"]);
    assert_eq!(eval.trace.logs.len(), 1);
    assert_eq!(eval.trace.logs[0].message, r#"picked opus {"fast":true}"#);

    let json = plan.plan_json().unwrap();
    assert_eq!(json["ready"], "yes");
    assert!(json.get("reason").is_none());
    assert_eq!(json["notes"], json!(["picked opus"]));
}

#[test]
fn plan_readiness_no_and_unknown_wire_shapes() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "check_ready.js",
        r#"
        export default function (req, ctx, next) {
            const p1 = next({ ...req, account: "spent" });
            if (p1.ready !== "no" || p1.reason !== "daily_cap") {
                throw new Error("bad no readiness: " + JSON.stringify(p1));
            }
            const p2 = next({ ...req, account: "mystery" });
            if (p2.ready !== "unknown" || p2.reason !== "stale_probe" || p2.readAt !== null) {
                throw new Error("bad unknown readiness: " + JSON.stringify(p2));
            }
            return p2;
        }
        "#,
    );

    let chain = Chain::load(tmp.path(), &stems(&["check_ready"])).unwrap();
    let base = SeatRequest::for_profile("claude");
    let outcome = chain
        .evaluate(&base, &sample_ctx(), &mut (), |req| {
            let mut fields = sample_fields(req);
            match req.account.as_ref().map(|login| login.as_str()) {
                Some("spent") => {
                    fields.readiness = PlanReadiness::No(PlanUnavailableReason::DailyCap);
                }
                Some("mystery") => {
                    fields.readiness = PlanReadiness::Unknown(PlanUnknownReason::StaleProbe);
                    fields.read_at = None;
                }
                _ => {}
            }
            Ok::<_, String>(ResolvedPlan { fields, handle: () })
        })
        .outcome
        .unwrap();
    assert!(matches!(outcome, EvalOutcome::Plan(_)));
}

#[test]
fn reject_and_hold_outcomes_carry_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "rejector.js",
        r#"
        export default function (req, ctx, next) {
            return reject("account not allowed", ["use --account work", "run rimz accounts"]);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "holder.js",
        r#"
        export default function (req, ctx, next) {
            return hold("waiting for quota reset", { key: "quota-5h" });
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let reject_chain = Chain::load(tmp.path(), &stems(&["rejector"])).unwrap();
    let outcome = reject_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap();
    let EvalOutcome::Reject(rejected) = outcome else {
        panic!("expected reject, got {outcome:?}");
    };
    assert_eq!(rejected.stem, "rejector");
    assert_eq!(rejected.file, tmp.path().join("rejector.js"));
    assert_eq!(rejected.reason, "account not allowed");
    assert_eq!(
        rejected.fixes,
        vec!["use --account work", "run rimz accounts"]
    );

    let hold_chain = Chain::load(tmp.path(), &stems(&["holder"])).unwrap();
    let outcome = hold_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap();
    let EvalOutcome::Hold(held) = outcome else {
        panic!("expected hold, got {outcome:?}");
    };
    assert_eq!(held.stem, "holder");
    assert_eq!(held.file, tmp.path().join("holder.js"));
    assert_eq!(held.reason, "waiting for quota reset");
    assert_eq!(held.key, "quota-5h");
}

#[test]
fn inner_reject_hold_and_refusal_survive_outer_try_catch_and_attempt_takes_them() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "swallow_return_undef.js",
        r#"
        export default function (req, ctx, next) {
            try {
                return next(req);
            } catch (e) {}
        }
        "#,
    );
    write_file(
        tmp.path(),
        "swallow_return_plan.js",
        r#"
        export default function (req, ctx, next) {
            const first = next({ ...req, model: "ok" });
            try {
                next({ ...req, model: "bad" });
            } catch (e) {}
            return first;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_reject.js",
        r#"
        export default function (req, ctx, next) {
            if (req.model === "ok") return next(req);
            return reject("blocked by policy", ["pick another model"]);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_hold.js",
        r#"
        export default function (req, ctx, next) {
            if (req.model === "ok") return next(req);
            return hold("cooldown", { key: "cool" });
        }
        "#,
    );
    write_file(
        tmp.path(),
        "attempt_balancer.js",
        r#"
        export default function (req, ctx, next) {
            const r1 = attempt(() => next({ ...req, model: "reject-me" }));
            if (!r1.reject || r1.reject.reason !== "blocked by policy" || r1.reject.fixes[0] !== "pick another model") {
                throw new Error("expected reject outcome, got " + JSON.stringify(r1));
            }
            const r2 = attempt(() => next({ ...req, model: "hold-me" }));
            if (!r2.hold || r2.hold.reason !== "cooldown" || r2.hold.key !== "cool") {
                throw new Error("expected hold outcome, got " + JSON.stringify(r2));
            }
            const r3 = attempt(() => next({ ...req, model: "refuse-me" }));
            if (!r3.refusal || r3.refusal.message !== "model refused by resolver") {
                throw new Error("expected refusal outcome, got " + JSON.stringify(r3));
            }
            const r4 = attempt(() => next({ ...req, model: "ok" }));
            if (!r4.plan) throw new Error("expected plan outcome");
            return r4.plan;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_mixed.js",
        r#"
        export default function (req, ctx, next) {
            if (req.model === "reject-me") return reject("blocked by policy", ["pick another model"]);
            if (req.model === "hold-me") return hold("cooldown", { key: "cool" });
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    for outer in ["swallow_return_undef", "swallow_return_plan"] {
        let chain = Chain::load(tmp.path(), &stems(&[outer, "inner_reject"])).unwrap();
        let outcome = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .unwrap();
        let EvalOutcome::Reject(rejected) = outcome else {
            panic!("{outer}: expected reject to survive try/catch, got {outcome:?}");
        };
        assert_eq!(rejected.stem, "inner_reject");
        assert_eq!(rejected.reason, "blocked by policy");

        let hold_chain = Chain::load(tmp.path(), &stems(&[outer, "inner_hold"])).unwrap();
        let outcome = hold_chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .unwrap();
        let EvalOutcome::Hold(held) = outcome else {
            panic!("{outer}: expected hold to survive try/catch, got {outcome:?}");
        };
        assert_eq!(held.stem, "inner_hold");
        assert_eq!(held.key, "cool");
    }

    let refusal_chain = Chain::load(tmp.path(), &stems(&["swallow_return_plan"])).unwrap();
    let outcome = refusal_chain
        .evaluate(&base, &sample_ctx(), &mut (), |req| {
            if req.model.as_deref() == Some("bad") {
                return Err("resolver said no");
            }
            Ok(ResolvedPlan {
                fields: sample_fields(req),
                handle: (),
            })
        })
        .outcome
        .unwrap();
    let EvalOutcome::Refusal(refusal) = outcome else {
        panic!("expected refusal to survive try/catch, got {outcome:?}");
    };
    assert_eq!(refusal.error, "resolver said no");
    assert_eq!(refusal.changes.len(), 1);
    assert_eq!(refusal.changes[0].stem, "swallow_return_plan");
    assert_eq!(refusal.changes[0].fields, vec![RequestField::Model]);

    let balancer = Chain::load(tmp.path(), &stems(&["attempt_balancer", "inner_mixed"])).unwrap();
    let outcome = balancer
        .evaluate(&base, &sample_ctx(), &mut (), |req| {
            if req.model.as_deref() == Some("refuse-me") {
                return Err("model refused by resolver");
            }
            Ok(ResolvedPlan {
                fields: sample_fields(req),
                handle: req.model.clone().unwrap_or_default(),
            })
        })
        .outcome
        .unwrap();
    let EvalOutcome::Plan(plan) = outcome else {
        panic!("expected plan after attempt recovery, got {outcome:?}");
    };
    assert_eq!(plan.handle, "ok");
}

#[test]
fn refusal_attributes_every_middleware_that_changed_refused_request() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "pass.js",
        r#"export default (req, ctx, next) => next(req);"#,
    );
    write_file(
        tmp.path(),
        "set_model.js",
        r#"
        export default function (req, ctx, next) {
            attempt(() => next({ ...req, effort: "low" }));
            return next({ ...req, model: "opus" });
        }
        "#,
    );
    write_file(
        tmp.path(),
        "set_account.js",
        r#"export default (req, ctx, next) => next({ ...req, account: "work" });"#,
    );

    let base = SeatRequest::for_profile("claude");

    let unchanged_chain = Chain::load(tmp.path(), &stems(&["pass"])).unwrap();
    let outcome = unchanged_chain
        .evaluate(&base, &sample_ctx(), &mut (), |_| {
            Err::<ResolvedPlan<()>, _>("base refused")
        })
        .outcome
        .unwrap();
    let EvalOutcome::Refusal(refusal) = outcome else {
        panic!("expected refusal, got {outcome:?}");
    };
    assert_eq!(refusal.error, "base refused");
    assert!(refusal.changes.is_empty());

    let chain = Chain::load(tmp.path(), &stems(&["set_model", "pass", "set_account"])).unwrap();
    let outcome = chain
        .evaluate(&base, &sample_ctx(), &mut (), |req| {
            if req.effort.as_deref() == Some("low") {
                return Err("dropped candidate refusal");
            }
            Err::<ResolvedPlan<()>, _>("final refusal")
        })
        .outcome
        .unwrap();
    let EvalOutcome::Refusal(refusal) = outcome else {
        panic!("expected refusal, got {outcome:?}");
    };
    assert_eq!(refusal.error, "final refusal");
    assert_eq!(refusal.changes.len(), 2);
    assert_eq!(refusal.changes[0].stem, "set_model");
    assert_eq!(refusal.changes[0].fields, vec![RequestField::Model]);
    assert_eq!(refusal.changes[1].stem, "set_account");
    assert_eq!(refusal.changes[1].fields, vec![RequestField::Account]);
}

#[test]
fn script_fault_survives_outer_try_catch_and_attempt() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "outer_catch.js",
        r#"
        export default function (req, ctx, next) {
            try {
                return next(req);
            } catch (e) {}
            return reject("should not win", []);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "outer_attempt.js",
        r#"
        export default function (req, ctx, next) {
            const res = attempt(() => next(req));
            return reject("attempt should not take fault", []);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_throw.js",
        r#"
        export default function (req, ctx, next) {
            throw new Error("inner bug");
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_decode_error.js",
        r#"
        export default function (req, ctx, next) {
            return next({ ...req, bogusField: 123 });
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    for outer in ["outer_catch", "outer_attempt"] {
        let throw_chain = Chain::load(tmp.path(), &stems(&[outer, "inner_throw"])).unwrap();
        let err = throw_chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .expect_err("inner throw must survive outer catch/attempt");
        let rendered = err.to_string();
        assert!(rendered.contains("inner_throw.js"), "{rendered}");
        assert!(rendered.contains("inner bug"), "{rendered}");
        assert!(err.location.is_some(), "{err:?}");

        let decode_chain = Chain::load(tmp.path(), &stems(&[outer, "inner_decode_error"])).unwrap();
        let err = decode_chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .expect_err("decode error must survive outer catch/attempt");
        let rendered = err.to_string();
        assert!(rendered.contains("inner_decode_error.js"), "{rendered}");
        assert!(rendered.contains("bogusField"), "{rendered}");
    }
}

#[test]
fn returning_another_invocations_plan_or_fake_object_is_chain_error() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "shared.js",
        r#"export const stash = { plan: null };"#,
    );
    write_file(
        tmp.path(),
        "inner_stash.js",
        r#"
        import { stash } from "./shared.js";
        export default function (req, ctx, next) {
            const plan = next(req);
            stash.plan = plan;
            return plan;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "outer_steal.js",
        r#"
        import { stash } from "./shared.js";
        export default function (req, ctx, next) {
            next(req);
            return stash.plan;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "outer_launder_via_note.js",
        r#"
        import { stash } from "./shared.js";
        export default function (req, ctx, next) {
            next(req);
            return note(stash.plan, "laundered");
        }
        "#,
    );
    write_file(
        tmp.path(),
        "fake_object.js",
        r#"
        export default function (req, ctx, next) {
            const plan = next(req);
            return { ...plan };
        }
        "#,
    );
    write_file(
        tmp.path(),
        "wrong_primitive.js",
        r#"
        export default function (req, ctx, next) {
            return 42;
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    for (chain_stems, offender) in [
        (vec!["outer_steal", "inner_stash"], "outer_steal.js"),
        (
            vec!["outer_launder_via_note", "inner_stash"],
            "outer_launder_via_note.js",
        ),
        (vec!["fake_object"], "fake_object.js"),
        (vec!["wrong_primitive"], "wrong_primitive.js"),
    ] {
        let chain = Chain::load(tmp.path(), &stems(&chain_stems)).unwrap();
        let err = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .expect_err("invalid plan return must fail");
        let rendered = err.to_string();
        assert!(rendered.contains(offender), "{rendered}");
    }
}

#[test]
fn note_on_dropped_candidate_is_absent_from_accepted_plan() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "pick.js",
        r#"
        export default function (req, ctx, next) {
            const first = note(next({ ...req, model: "first" }), "dropped note");
            if (first.notes[0] !== "dropped note") throw new Error("expected note on first");
            const second = next({ ...req, model: "second" });
            return note(second, "kept note");
        }
        "#,
    );

    let chain = Chain::load(tmp.path(), &stems(&["pick"])).unwrap();
    let base = SeatRequest::for_profile("claude");
    let outcome = chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap();
    let EvalOutcome::Plan(plan) = outcome else {
        panic!("expected plan, got {outcome:?}");
    };
    assert_eq!(plan.request.model.as_deref(), Some("second"));
    assert_eq!(plan.notes, vec!["kept note"]);
}

#[test]
fn purity_promise_clock_random_and_weak_collections_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "async_mw.js",
        r#"export default async function (req, ctx, next) { return next(req); }"#,
    );
    write_file(
        tmp.path(),
        "promise_mw.js",
        r#"export default function (req, ctx, next) { return Promise.resolve(next(req)); }"#,
    );
    write_file(
        tmp.path(),
        "clock_now.js",
        r#"
        export default function (req, ctx, next) {
            try { Date.now(); } catch {}
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "clock_ctor.js",
        r#"
        export default function (req, ctx, next) {
            new Date();
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "clock_call.js",
        r#"
        export default function (req, ctx, next) {
            Date();
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "zone_local.js",
        r#"
        export default function (req, ctx, next) {
            const d = new Date(ctx.now);
            d.getHours();
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "random_mw.js",
        r#"
        export default function (req, ctx, next) {
            try { Math.random(); } catch {}
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "zoned_date_ok.js",
        r#"
        export default function (req, ctx, next) {
            const d = new Date(ctx.now);
            if (d.getUTCHours() !== 12) throw new Error("unexpected hour");
            if (typeof WeakMap !== "undefined" || typeof WeakSet !== "undefined") {
                throw new Error("WeakMap/WeakSet must be removed");
            }
            if (typeof setTimeout !== "undefined") {
                throw new Error("timers must be absent");
            }
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    for name in [
        "async_mw",
        "promise_mw",
        "clock_now",
        "clock_ctor",
        "clock_call",
        "zone_local",
        "random_mw",
    ] {
        let chain = Chain::load(tmp.path(), &stems(&[name])).unwrap();
        let Err(err) = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
        else {
            panic!("{name} must be refused");
        };
        let rendered = err.to_string();
        assert!(rendered.contains(&format!("{name}.js")), "{rendered}");
    }

    let ok_chain = Chain::load(tmp.path(), &stems(&["zoned_date_ok"])).unwrap();
    let outcome = ok_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap();
    assert!(matches!(outcome, EvalOutcome::Plan(_)));
}

#[test]
fn zoned_date_parses_rfc3339_fractions_and_refuses_unzoned_strings() {
    let tmp = tempfile::tempdir().unwrap();
    let base_sec = "2026-12-15T21:36:58Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_millisecond();
    let cases = [
        ("2026-12-15T21:36:58.2Z", base_sec + 200),
        ("2026-12-15T21:36:58.23Z", base_sec + 230),
        ("2026-12-15T21:36:58.231Z", base_sec + 231),
        ("2026-12-15T21:36:58.2311Z", base_sec + 231),
        ("2026-12-15T21:36:58.231109Z", base_sec + 231),
        ("2026-12-15T21:36:58.231109876Z", base_sec + 231),
        ("2026-12-15T21:36:58.231999999Z", base_sec + 231),
        ("2026-12-15T23:36:58.231109876+02:00", base_sec + 231),
        ("2026-12-15T16:06:58.231999999-05:30", base_sec + 231),
    ];
    let cases_json = serde_json::to_string(&cases).unwrap();
    write_file(
        tmp.path(),
        "fractions_ok.js",
        &format!(
            r#"
            const CASES = {cases_json};
            export default function (req, ctx, next) {{
                String.prototype.slice = () => "tampered";
                for (const [text, expected] of CASES) {{
                    const fromCtor = new Date(text).getTime();
                    const fromParse = Date.parse(text);
                    if (fromCtor !== expected || fromParse !== expected) {{
                        throw new Error(`${{text}}: ctor=${{fromCtor}} parse=${{fromParse}} expected=${{expected}}`);
                    }}
                }}
                return next(req);
            }}
            "#
        ),
    );

    let base = SeatRequest::for_profile("claude");
    let ok_chain = Chain::load(tmp.path(), &stems(&["fractions_ok"])).unwrap();
    let outcome = ok_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect("RFC 3339 timestamps with 1-9 fractional digits must parse");
    assert!(matches!(outcome, EvalOutcome::Plan(_)));

    let refused_inputs = [
        (
            "unzoned_bare_ctor",
            "new Date('2026-12-15T21:36:58')",
            "2026-12-15T21:36:58",
        ),
        (
            "unzoned_bare_parse",
            "Date.parse('2026-12-15T21:36:58')",
            "2026-12-15T21:36:58",
        ),
        (
            "unzoned_ms_ctor",
            "new Date('2026-12-15T21:36:58.231')",
            "2026-12-15T21:36:58.231",
        ),
        (
            "unzoned_ns_ctor",
            "new Date('2026-12-15T21:36:58.231109876')",
            "2026-12-15T21:36:58.231109876",
        ),
        (
            "unzoned_ns_parse",
            "Date.parse('2026-12-15T21:36:58.231109876')",
            "2026-12-15T21:36:58.231109876",
        ),
        (
            "empty_fraction",
            "new Date('2026-12-15T21:36:58.Z')",
            "2026-12-15T21:36:58.Z",
        ),
        (
            "ten_digit_fraction",
            "new Date('2026-12-15T21:36:58.1234567890Z')",
            "2026-12-15T21:36:58.1234567890Z",
        ),
    ];
    let mut results = Vec::new();
    for (stem, expr, raw) in refused_inputs {
        write_file(
            tmp.path(),
            &format!("{stem}.js"),
            &format!(
                r#"
                export default function (req, ctx, next) {{
                    {expr};
                    return next(req);
                }}
                "#
            ),
        );
        let chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let actual = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .err()
            .map(|err| err.message);
        results.push((
            stem,
            actual,
            format!(
                "launch middleware has no time zone: give '{raw}' its zone, such as `Z` or `+02:00`"
            ),
        ));
    }
    let observed: Vec<_> = results
        .iter()
        .map(|(stem, actual, _)| (*stem, actual.clone()))
        .collect();
    let expected: Vec<_> = results
        .iter()
        .map(|(stem, _, message)| (*stem, Some(message.clone())))
        .collect();
    assert_eq!(observed, expected);
}

#[test]
fn heap_cap_wall_limit_and_next_call_cap_fail_naming_file() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "passthrough.js",
        r#"export default (req, ctx, next) => next(req);"#,
    );
    write_file(
        tmp.path(),
        "oom.js",
        r#"
        export default function (req, ctx, next) {
            const chunks = [];
            try {
                for (let i = 0; i < 1000; i++) {
                    chunks.push("x".repeat(1024 * 1024));
                }
            } catch {}
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "spin.js",
        r#"
        export default function (req, ctx, next) {
            while (true) {}
        }
        "#,
    );
    write_file(
        tmp.path(),
        "promise_spin.js",
        r#"
        export default function (req, ctx, next) {
            const loop = () => Promise.resolve().then(loop);
            loop();
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "slow_next.js",
        r#"
        export default function (req, ctx, next) {
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "sixteen.js",
        r#"
        export default function (req, ctx, next) {
            let plan;
            for (let i = 0; i < 16; i++) {
                plan = next({ ...req, model: "m" + i });
            }
            return plan;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "seventeen.js",
        r#"
        export default function (req, ctx, next) {
            let plan;
            for (let i = 0; i < 17; i++) {
                plan = next({ ...req, model: "m" + i });
            }
            return plan;
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    let passthrough = Chain::load(tmp.path(), &stems(&["passthrough"])).unwrap();
    let outcome = passthrough
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap();
    assert!(matches!(outcome, EvalOutcome::Plan(_)));

    let oom_chain = Chain::load(tmp.path(), &stems(&["oom"])).unwrap();
    let oom_err = oom_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect_err("heap cap must fail even if caught");
    assert!(oom_err.to_string().contains("oom.js"), "{oom_err}");
    assert!(oom_err.to_string().contains("memory limit"), "{oom_err}");

    let short_wall = Limits {
        wall_time: Duration::from_millis(40),
        ..Limits::DEFAULT
    };

    let spin_chain = Chain::load(tmp.path(), &stems(&["spin"])).unwrap();
    let spin_err = engine::evaluate_chain(
        &spin_chain,
        &base,
        &sample_ctx(),
        &mut (),
        short_wall,
        ok_next,
    )
    .outcome
    .expect_err("JS spin loop must hit wall limit");
    assert!(spin_err.to_string().contains("spin.js"), "{spin_err}");
    assert!(
        spin_err.to_string().contains("wall-time limit"),
        "{spin_err}"
    );

    let promise_spin_chain = Chain::load(tmp.path(), &stems(&["promise_spin"])).unwrap();
    let promise_spin_err = engine::evaluate_chain(
        &promise_spin_chain,
        &base,
        &sample_ctx(),
        &mut (),
        short_wall,
        ok_next,
    )
    .outcome
    .expect_err("endless promise chain must hit wall limit");
    assert!(
        promise_spin_err.to_string().contains("promise_spin.js"),
        "{promise_spin_err}"
    );
    assert!(
        promise_spin_err.to_string().contains("wall-time limit"),
        "{promise_spin_err}"
    );

    let slow_chain = Chain::load(tmp.path(), &stems(&["slow_next"])).unwrap();
    let slow_err = engine::evaluate_chain(
        &slow_chain,
        &base,
        &sample_ctx(),
        &mut (),
        short_wall,
        |req| {
            std::thread::sleep(Duration::from_millis(60));
            ok_next(req)
        },
    )
    .outcome
    .expect_err("host time inside next must count toward wall limit");
    assert!(slow_err.to_string().contains("slow_next.js"), "{slow_err}");
    assert!(
        slow_err.to_string().contains("wall-time limit"),
        "{slow_err}"
    );

    let sixteen = Chain::load(tmp.path(), &stems(&["sixteen"])).unwrap();
    let mut sixteen_calls = 0usize;
    let outcome = sixteen
        .evaluate(&base, &sample_ctx(), &mut (), |req| {
            sixteen_calls += 1;
            ok_next(req)
        })
        .outcome
        .unwrap();
    assert!(matches!(outcome, EvalOutcome::Plan(_)));
    assert_eq!(sixteen_calls, 16);

    let seventeen = Chain::load(tmp.path(), &stems(&["seventeen"])).unwrap();
    let mut seventeen_calls = 0usize;
    let seventeen_err = seventeen
        .evaluate(&base, &sample_ctx(), &mut (), |req| {
            seventeen_calls += 1;
            ok_next(req)
        })
        .outcome
        .expect_err("17th next call must fail");
    assert_eq!(seventeen_calls, 16);
    assert!(
        seventeen_err.to_string().contains("seventeen.js"),
        "{seventeen_err}"
    );
    assert!(
        seventeen_err.to_string().contains("16 `next` calls"),
        "{seventeen_err}"
    );
}

#[test]
fn imports_confined_symlinks_checked_dynamic_import_refused_and_snapshot_cached() {
    let parent = tempfile::tempdir().unwrap();
    let mw_dir = parent.path().join("middleware");
    fs::create_dir_all(&mw_dir).unwrap();
    write_file(parent.path(), "outside.js", "export const secret = 1;");

    write_file(
        &mw_dir,
        "helpers/pick.js",
        r#"export const MODEL = "opus";"#,
    );
    write_file(
        &mw_dir,
        "good.js",
        r#"
        import { MODEL } from "./helpers/pick.js";
        export default (req, ctx, next) => next({ ...req, model: MODEL });
        "#,
    );
    write_file(
        &mw_dir,
        "escape_rel.js",
        r#"
        import { secret } from "../outside.js";
        export default (req, ctx, next) => next({ ...req, model: String(secret) });
        "#,
    );
    symlink(
        parent.path().join("outside.js"),
        mw_dir.join("sym_helper.js"),
    )
    .unwrap();
    write_file(
        &mw_dir,
        "escape_sym_import.js",
        r#"
        import { secret } from "./sym_helper.js";
        export default (req, ctx, next) => next({ ...req, model: String(secret) });
        "#,
    );
    symlink(
        parent.path().join("outside.js"),
        mw_dir.join("escape_sym_entry.js"),
    )
    .unwrap();
    write_file(
        &mw_dir,
        "bare_import.js",
        r#"
        import foo from "pkg";
        export default (req, ctx, next) => next(req);
        "#,
    );
    write_file(
        &mw_dir,
        "dyn_return.js",
        r#"
        export default function (req, ctx, next) {
            return import("./helpers/pick.js");
        }
        "#,
    );
    write_file(
        &mw_dir,
        "dyn_swallowed.js",
        r#"
        export default function (req, ctx, next) {
            import("./helpers/pick.js").catch(() => {});
            return next(req);
        }
        "#,
    );
    write_file(
        &mw_dir,
        "syntax_bad.js",
        "const ok = 1;\nconst bad = @@@;\nexport default (req, ctx, next) => next(req);\n",
    );
    write_file(&mw_dir, "not_fn.js", "export default 123;");

    let base = SeatRequest::for_profile("claude");

    let good = Chain::load(&mw_dir, &stems(&["good"])).unwrap();
    fs::write(
        mw_dir.join("helpers/pick.js"),
        r#"export const MODEL = "mutated";"#,
    )
    .unwrap();
    fs::remove_file(mw_dir.join("good.js")).unwrap();
    let outcome = good
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap();
    let EvalOutcome::Plan(plan) = outcome else {
        panic!("expected cached snapshot plan, got {outcome:?}");
    };
    assert_eq!(plan.request.model.as_deref(), Some("opus"));

    for bad in [
        "escape_rel",
        "escape_sym_import",
        "escape_sym_entry",
        "bare_import",
        "not_fn",
    ] {
        let Err(err) = Chain::load(&mw_dir, &stems(&[bad])) else {
            panic!("{bad} must fail to load");
        };
        assert!(err.to_string().contains(&format!("{bad}.js")), "{err}");
    }

    let missing_err = Chain::load(&mw_dir, &stems(&["missing"])).expect_err("missing must fail");
    assert!(
        missing_err
            .to_string()
            .contains(&mw_dir.join("missing.js").display().to_string()),
        "{missing_err}"
    );

    let syntax_err =
        Chain::load(&mw_dir, &stems(&["syntax_bad"])).expect_err("syntax error must fail");
    let rendered = syntax_err.to_string();
    assert!(rendered.contains("syntax_bad.js:2"), "{rendered}");

    for dyn_name in ["dyn_return", "dyn_swallowed"] {
        let chain = Chain::load(&mw_dir, &stems(&[dyn_name])).unwrap();
        let Err(err) = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
        else {
            panic!("{dyn_name} must refuse dynamic import");
        };
        assert!(err.to_string().contains(&format!("{dyn_name}.js")), "{err}");
    }
}

#[test]
fn module_state_does_not_carry_from_seat_zero_to_seat_one() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "stateful.js",
        r#"
        let count = 0;
        export default function (req, ctx, next) {
            count += 1;
            return next({ ...req, maxTurns: count });
        }
        "#,
    );

    let chain = Chain::load(tmp.path(), &stems(&["stateful"])).unwrap();
    let base = SeatRequest::for_profile("claude");

    let EvalOutcome::Plan(seat0) = chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap()
    else {
        panic!("expected seat 0 plan");
    };
    let EvalOutcome::Plan(seat1) = chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap()
    else {
        panic!("expected seat 1 plan");
    };
    assert_eq!(seat0.request.max_turns, Some(1));
    assert_eq!(seat1.request.max_turns, Some(1));
}

#[test]
fn check_chain_reports_each_listed_file_independently() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "valid.js",
        r#"export default (req, ctx, next) => next(req);"#,
    );
    write_file(tmp.path(), "bad_export.js", r#"export const x = 1;"#);
    write_file(tmp.path(), "throws.js", r#"throw new Error("boom");"#);

    let checks = check_chain(
        tmp.path(),
        &stems(&["valid", "missing", "bad_export", "throws"]),
    );
    assert_eq!(checks.len(), 4);
    assert_eq!(checks[0].stem, "valid");
    assert!(checks[0].error.is_none(), "{:?}", checks[0].error);

    assert_eq!(checks[1].stem, "missing");
    let missing_err = checks[1].error.as_ref().expect("missing should fail");
    assert!(
        missing_err
            .to_string()
            .contains(&tmp.path().join("missing.js").display().to_string()),
        "{missing_err}"
    );

    assert_eq!(checks[2].stem, "bad_export");
    assert!(checks[2].error.is_some());

    assert_eq!(checks[3].stem, "throws");
    let throws_err = checks[3].error.as_ref().expect("throws should fail");
    assert!(throws_err.to_string().contains("boom"), "{throws_err}");
}

#[test]
fn check_chain_refuses_a_fifo_without_opening_it() {
    let tmp = tempfile::tempdir().unwrap();
    nix::unistd::mkfifo(&tmp.path().join("route.js"), nix::sys::stat::Mode::S_IRWXU)
        .expect("mkfifo");

    let checks = check_chain(tmp.path(), &stems(&["route"]));
    assert_eq!(checks.len(), 1);
    let err = checks[0].error.as_ref().expect("a fifo should fail");
    assert!(
        err.to_string().contains("path is not a regular file"),
        "{err}"
    );
}

#[test]
fn invalid_helper_arguments_and_top_level_restrictions_fail_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "bad_reject_empty.js",
        r#"export default () => reject("   ", []);"#,
    );
    write_file(
        tmp.path(),
        "bad_reject_fixes.js",
        r#"export default () => reject("no", "not-an-array");"#,
    );
    write_file(
        tmp.path(),
        "bad_hold_missing_key.js",
        r#"export default () => hold("wait", {});"#,
    );
    write_file(
        tmp.path(),
        "bad_hold_extra_key.js",
        r#"export default () => hold("wait", { key: "k", extra: 1 });"#,
    );
    write_file(
        tmp.path(),
        "bad_note_fake.js",
        r#"export default (req, ctx, next) => { next(req); return note({}, "hi"); };"#,
    );
    write_file(
        tmp.path(),
        "bad_attempt_arg.js",
        r#"export default () => attempt(123);"#,
    );
    write_file(
        tmp.path(),
        "swallow_then_attempt.js",
        r#"
        export default function (req, ctx, next) {
            try {
                next({ ...req, model: "bad" });
            } catch {}
            attempt(() => next({ ...req, model: "ok" }));
            return next({ ...req, model: "ok" });
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_reject.js",
        r#"
        export default function (req, ctx, next) {
            if (req.model === "bad") return reject("first reject", []);
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "top_level_await.js",
        r#"
        const x = await Promise.resolve(1);
        export default (req, ctx, next) => next(req);
        "#,
    );
    write_file(
        tmp.path(),
        "top_level_clock.js",
        r#"
        try { Date.now(); } catch {}
        export default (req, ctx, next) => next(req);
        "#,
    );
    write_file(
        tmp.path(),
        "helpers/broken.js",
        "export const a = 1;\nexport const b = @@@;\n",
    );
    write_file(
        tmp.path(),
        "imports_broken.js",
        r#"
        import { a } from "./helpers/broken.js";
        export default (req, ctx, next) => next({ ...req, maxTurns: a });
        "#,
    );
    write_file(
        tmp.path(),
        "helpers/real.js",
        r#"export const M = "haiku";"#,
    );
    symlink(
        tmp.path().join("helpers/real.js"),
        tmp.path().join("helpers/link.js"),
    )
    .unwrap();
    write_file(
        tmp.path(),
        "uses_internal_link.js",
        r#"
        import { M } from "./helpers/link.js";
        export default (req, ctx, next) => next({ ...req, model: M });
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    for bad in [
        "bad_reject_empty",
        "bad_reject_fixes",
        "bad_hold_missing_key",
        "bad_hold_extra_key",
        "bad_note_fake",
        "bad_attempt_arg",
    ] {
        let chain = Chain::load(tmp.path(), &stems(&[bad])).unwrap();
        let Err(err) = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
        else {
            panic!("{bad} must fail");
        };
        assert!(err.to_string().contains(&format!("{bad}.js")), "{err}");
    }

    let steal_chain = Chain::load(
        tmp.path(),
        &stems(&["swallow_then_attempt", "inner_reject"]),
    )
    .unwrap();
    let outcome = steal_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap();
    let EvalOutcome::Reject(rejected) = outcome else {
        panic!("pre-latched reject must not be stolen by later attempt, got {outcome:?}");
    };
    assert_eq!(rejected.reason, "first reject");

    let tla = Chain::load(tmp.path(), &stems(&["top_level_await"]))
        .expect_err("top-level await must fail load");
    assert!(tla.to_string().contains("top-level await"), "{tla}");

    let tlc = Chain::load(tmp.path(), &stems(&["top_level_clock"]))
        .expect_err("top-level clock must fail load even when caught");
    assert!(tlc.to_string().contains("no clock"), "{tlc}");

    let helper_syn = Chain::load(tmp.path(), &stems(&["imports_broken"]))
        .expect_err("helper syntax error must fail load");
    let rendered = helper_syn.to_string();
    assert!(rendered.contains("imports_broken.js"), "{rendered}");
    assert!(rendered.contains("broken.js:2"), "{rendered}");

    let internal_link = Chain::load(tmp.path(), &stems(&["uses_internal_link"])).unwrap();
    fs::remove_file(tmp.path().join("helpers/link.js")).unwrap();
    fs::remove_file(tmp.path().join("helpers/real.js")).unwrap();
    let EvalOutcome::Plan(plan) = internal_link
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap()
    else {
        panic!("internal symlink must evaluate from cached snapshot");
    };
    assert_eq!(plan.request.model.as_deref(), Some("haiku"));
}

#[test]
fn bootstrap_and_passthrough_heap_have_fourfold_headroom_under_default_cap() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "pass.js",
        r#"export default (req, ctx, next) => next(req);"#,
    );
    let chain = Chain::load(tmp.path(), &stems(&["pass"])).unwrap();
    let base = SeatRequest::for_profile("claude");

    let mut lo = 1usize;
    let mut hi = Limits::DEFAULT.memory;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let limits = Limits {
            memory: mid,
            ..Limits::DEFAULT
        };
        if engine::evaluate_chain(&chain, &base, &sample_ctx(), &mut (), limits, ok_next)
            .outcome
            .is_ok()
        {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let passthrough_peak_bytes = lo;
    assert!(
        passthrough_peak_bytes * 4 <= Limits::DEFAULT.memory,
        "passthrough peak {passthrough_peak_bytes} bytes lacks 4x headroom under default cap {}",
        Limits::DEFAULT.memory
    );
}

#[test]
fn unbounded_recursion_returns_chain_error_without_aborting() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "recurse.js",
        "export default function f(req, ctx, next) { return f(req, ctx, next); }\n",
    );
    write_file(
        tmp.path(),
        "recurse_attempt.js",
        "export default function f(req, ctx, next) { return attempt(() => f(req, ctx, next)); }\n",
    );
    write_file(
        tmp.path(),
        "recurse_load.js",
        "function f() { return f(); }\nf();\nexport default (req, ctx, next) => next(req);\n",
    );

    let base = SeatRequest::for_profile("claude");

    let chain = Chain::load(tmp.path(), &stems(&["recurse"])).unwrap();
    let err = chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect_err("unbounded recursion must return a chain error");
    assert!(err.to_string().contains("recurse.js"), "{err}");
    assert!(err.message.to_ascii_lowercase().contains("stack"), "{err}");

    let attempt_chain = Chain::load(tmp.path(), &stems(&["recurse_attempt"])).unwrap();
    let attempt_err = attempt_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect_err("unbounded recursion through attempt must return a chain error");
    assert!(
        attempt_err.to_string().contains("recurse_attempt.js"),
        "{attempt_err}"
    );
    assert!(
        attempt_err.message.to_ascii_lowercase().contains("stack"),
        "{attempt_err}"
    );

    let load_err = Chain::load(tmp.path(), &stems(&["recurse_load"]))
        .expect_err("top-level unbounded recursion must return a chain error");
    assert!(
        load_err.to_string().contains("recurse_load.js"),
        "{load_err}"
    );
    assert!(
        load_err.message.to_ascii_lowercase().contains("stack"),
        "{load_err}"
    );
}

#[test]
fn async_callback_or_middleware_over_latched_outcome_fails_as_promise_error() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "inner_reject.js",
        r#"export default () => reject("blocked", []);"#,
    );
    write_file(
        tmp.path(),
        "inner_hold.js",
        r#"export default () => hold("waiting", { key: "k" });"#,
    );
    write_file(
        tmp.path(),
        "attempt_async.js",
        r#"
        export default function (req, ctx, next) {
            const out = attempt(async () => next(req));
            return out.plan ?? next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "async_outer.js",
        r#"
        export default async function (req, ctx, next) {
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "thenable_outer.js",
        r#"
        export default function (req, ctx, next) {
            try { next(req); } catch {}
            return { then() {} };
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    let attempt_refusal = Chain::load(tmp.path(), &stems(&["attempt_async"])).unwrap();
    let err = attempt_refusal
        .evaluate(&base, &sample_ctx(), &mut (), |_| {
            Err::<ResolvedPlan<String>, _>("resolver refused")
        })
        .outcome
        .expect_err("async attempt over refusal must fail as chain error");
    assert!(err.to_string().contains("attempt_async.js"), "{err}");
    assert!(err.to_string().contains("promise"), "{err}");

    let attempt_reject =
        Chain::load(tmp.path(), &stems(&["attempt_async", "inner_reject"])).unwrap();
    let err = attempt_reject
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect_err("async attempt over inner reject must fail as chain error");
    assert!(err.to_string().contains("attempt_async.js"), "{err}");
    assert!(err.to_string().contains("promise"), "{err}");

    let async_hold = Chain::load(tmp.path(), &stems(&["async_outer", "inner_hold"])).unwrap();
    let err = async_hold
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect_err("async middleware over inner hold must fail as chain error");
    assert!(err.to_string().contains("async_outer.js"), "{err}");
    assert!(err.to_string().contains("promise"), "{err}");

    let async_refusal = Chain::load(tmp.path(), &stems(&["async_outer"])).unwrap();
    let err = async_refusal
        .evaluate(&base, &sample_ctx(), &mut (), |_| {
            Err::<ResolvedPlan<String>, _>("resolver refused")
        })
        .outcome
        .expect_err("async middleware over refusal must fail as chain error");
    assert!(err.to_string().contains("async_outer.js"), "{err}");
    assert!(err.to_string().contains("promise"), "{err}");

    let thenable_reject =
        Chain::load(tmp.path(), &stems(&["thenable_outer", "inner_reject"])).unwrap();
    let err = thenable_reject
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect_err("thenable returned over inner reject must fail as chain error");
    assert!(err.to_string().contains("thenable_outer.js"), "{err}");
    assert!(err.to_string().contains("promise"), "{err}");
}

#[test]
fn invalid_next_request_field_types_fail_as_chain_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let cases: [(&str, &str, &[&str]); 13] = [
        (
            "fn_account",
            r#"export default (req, ctx, next) => next({ ...req, account: () => "work" });"#,
            &["account", "function"],
        ),
        (
            "ctor_fn_account",
            r#"export default (req, ctx, next) => next({ ...req, account: function () { return "work"; } });"#,
            &["account", "function"],
        ),
        (
            "sym_account",
            r#"export default (req, ctx, next) => next({ ...req, account: Symbol("work") });"#,
            &["account", "symbol"],
        ),
        (
            "undef_account",
            r#"export default (req, ctx, next) => next({ ...req, account: undefined });"#,
            &["account", "undefined"],
        ),
        (
            "undef_unknown",
            r#"export default (req, ctx, next) => next({ ...req, typo: undefined });"#,
            &["typo", "undefined"],
        ),
        (
            "nan_turns",
            r#"export default (req, ctx, next) => next({ ...req, maxTurns: NaN });"#,
            &["maxTurns", "non-finite number"],
        ),
        (
            "inf_turns",
            r#"export default (req, ctx, next) => next({ ...req, maxTurns: Infinity });"#,
            &["maxTurns", "non-finite number"],
        ),
        (
            "float_turns",
            r#"export default (req, ctx, next) => next({ ...req, maxTurns: 1.5 });"#,
            &["maxTurns"],
        ),
        (
            "neg_turns",
            r#"export default (req, ctx, next) => next({ ...req, maxTurns: -1 });"#,
            &["maxTurns"],
        ),
        (
            "string_fast",
            r#"export default (req, ctx, next) => next({ ...req, fast: "true" });"#,
            &["fast"],
        ),
        (
            "null_req",
            r#"export default (req, ctx, next) => next(null);"#,
            &["object"],
        ),
        (
            "array_req",
            r#"export default (req, ctx, next) => next([]);"#,
            &["object"],
        ),
        (
            "date_req",
            r#"export default (req, ctx, next) => next(new Date(0));"#,
            &[],
        ),
    ];
    for (stem, src, _) in cases {
        write_file(tmp.path(), &format!("{stem}.js"), src);
    }
    write_file(
        tmp.path(),
        "sym_key.js",
        r#"export default (req, ctx, next) => next({ ...req, [Symbol("k")]: "v" });"#,
    );
    write_file(
        tmp.path(),
        "proto_req.js",
        r#"export default (req, ctx, next) => next(Object.assign(Object.create({ inherited: "ignored" }), req));"#,
    );
    write_file(
        tmp.path(),
        "clear_account.js",
        r#"export default (req, ctx, next) => next({ ...req, account: null });"#,
    );
    write_file(
        tmp.path(),
        "big_turns.js",
        r#"export default (req, ctx, next) => next({ ...req, maxTurns: 3000000000 });"#,
    );

    let mut base = SeatRequest::for_profile("claude");
    base.account = Some("work".parse().unwrap());
    base.max_turns = Some(5);

    for (stem, _, expected_parts) in cases {
        let chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let err = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .expect_err(&format!("{stem} must fail request decode as chain error"));
        let rendered = err.to_string();
        assert!(rendered.contains(&format!("{stem}.js")), "{rendered}");
        for part in expected_parts {
            assert!(
                rendered.contains(part),
                "{stem}: expected error to contain `{part}`, got: {rendered}"
            );
        }
    }

    for stem in ["sym_key", "proto_req"] {
        let chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let EvalOutcome::Plan(plan) = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .unwrap()
        else {
            panic!("{stem} must succeed with stringify-ignored properties");
        };
        assert_eq!(plan.request, base);
    }

    let clear = Chain::load(tmp.path(), &stems(&["clear_account"])).unwrap();
    let EvalOutcome::Plan(plan) = clear
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap()
    else {
        panic!("clearing account with null must still succeed");
    };
    assert_eq!(plan.request.account, None);

    let big = Chain::load(tmp.path(), &stems(&["big_turns"])).unwrap();
    let EvalOutcome::Plan(plan) = big
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap()
    else {
        panic!("large u32 maxTurns must succeed");
    };
    assert_eq!(plan.request.max_turns, Some(3_000_000_000));
}

#[test]
fn blank_and_padded_model_or_effort_normalize_on_decode() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "blank_preset.js",
        r#"export default (req, ctx, next) => next({ ...req, model: "   ", effort: "  " });"#,
    );
    write_file(
        tmp.path(),
        "padded_preset.js",
        r#"export default (req, ctx, next) => next({ ...req, model: " opus ", effort: " high " });"#,
    );

    let base = SeatRequest::for_profile("claude");

    let blank = Chain::load(tmp.path(), &stems(&["blank_preset"])).unwrap();
    let EvalOutcome::Plan(plan) = blank
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap()
    else {
        panic!("blank preset must decode as unset");
    };
    assert_eq!(plan.request.model, None);
    assert_eq!(plan.request.effort, None);
    assert!(changed_fields(&base, &plan.request).is_empty());

    let EvalOutcome::Refusal(refusal) = blank
        .evaluate(&base, &sample_ctx(), &mut (), |_| {
            Err::<ResolvedPlan<String>, _>("nope")
        })
        .outcome
        .unwrap()
    else {
        panic!("expected refusal");
    };
    assert!(
        refusal.changes.is_empty(),
        "blank model/effort must not blame middleware: {:?}",
        refusal.changes
    );

    let padded = Chain::load(tmp.path(), &stems(&["padded_preset"])).unwrap();
    let EvalOutcome::Plan(plan) = padded
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap()
    else {
        panic!("padded preset must decode cleanly");
    };
    assert_eq!(plan.request.model.as_deref(), Some("opus"));
    assert_eq!(plan.request.effort.as_deref(), Some("high"));

    let mut same_base = SeatRequest::for_profile("claude");
    same_base.model = Some("opus".to_owned());
    same_base.effort = Some("high".to_owned());
    let EvalOutcome::Refusal(refusal) = padded
        .evaluate(&same_base, &sample_ctx(), &mut (), |_| {
            Err::<ResolvedPlan<String>, _>("nope")
        })
        .outcome
        .unwrap()
    else {
        panic!("expected refusal");
    };
    assert!(
        refusal.changes.is_empty(),
        "padded same model/effort must not blame middleware: {:?}",
        refusal.changes
    );
}

type FactResponder = Box<dyn FnMut(&FactKey) -> Result<(FactKey, Value), String>>;
type CountPartsResponder = Box<dyn FnMut(&str, Option<LimitWindow>) -> Result<LabelCount, String>>;

struct RecordingFacts {
    props: &'static [&'static str],
    data: Vec<String>,
    calls: Vec<FactKey>,
    responder: FactResponder,
    count_parts: Option<CountPartsResponder>,
    enforce_limits: bool,
}

impl RecordingFacts {
    fn new(
        props: &'static [&'static str],
        mut responder: impl FnMut(&FactKey) -> Result<Value, String> + 'static,
    ) -> Self {
        Self::with_canonical(props, move |fact| {
            responder(fact).map(|val| (fact.clone(), val))
        })
    }

    fn with_canonical(
        props: &'static [&'static str],
        responder: impl FnMut(&FactKey) -> Result<(FactKey, Value), String> + 'static,
    ) -> Self {
        Self {
            props,
            data: Vec::new(),
            calls: Vec::new(),
            responder: Box::new(responder),
            count_parts: None,
            enforce_limits: true,
        }
    }

    fn with_count_parts(
        props: &'static [&'static str],
        mut responder: impl FnMut(&str) -> Result<LabelCount, String> + 'static,
    ) -> Self {
        Self::with_windowed_count_parts(props, move |key, _per| responder(key))
    }

    fn with_windowed_count_parts(
        props: &'static [&'static str],
        responder: impl FnMut(&str, Option<LimitWindow>) -> Result<LabelCount, String> + 'static,
    ) -> Self {
        Self {
            props,
            data: Vec::new(),
            calls: Vec::new(),
            responder: Box::new(|fact| Err(format!("unexpected fact {fact:?}"))),
            count_parts: Some(Box::new(responder)),
            enforce_limits: true,
        }
    }

    fn with_enforce_limits(mut self, enforce_limits: bool) -> Self {
        self.enforce_limits = enforce_limits;
        self
    }

    fn with_data_sources(mut self, names: &[&str]) -> Self {
        self.data = names.iter().map(|name| (*name).to_owned()).collect();
        self
    }
}

impl FactReader for RecordingFacts {
    fn properties(&self) -> &'static [&'static str] {
        self.props
    }

    fn data_sources(&self) -> Vec<String> {
        self.data.clone()
    }

    fn read(&mut self, fact: &FactKey) -> Result<(FactKey, Value), String> {
        self.calls.push(fact.clone());
        (self.responder)(fact)
    }

    fn read_count(&mut self, key: &str, per: Option<LimitWindow>) -> Result<LabelCount, String> {
        let per_canon = per.map(LimitWindow::canonical);
        if let Some(count_parts) = self.count_parts.as_mut() {
            self.calls.push(FactKey::Count {
                key: key.to_owned(),
                per: per_canon,
            });
            return count_parts(key, per);
        }
        let (_, value) = self.read(&FactKey::Count {
            key: key.to_owned(),
            per: per_canon,
        })?;
        let external = value
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .ok_or_else(|| format!("invalid count value for `{key}`"))?;
        Ok(LabelCount {
            external,
            earlier_seats: 0,
        })
    }

    fn enforce_limits(&self) -> bool {
        self.enforce_limits
    }
}

#[test]
fn lazy_properties_do_not_fire_on_inspect_and_return_same_frozen_value() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "inspect_only.js",
        r#"
        export default function (req, ctx, next) {
            if (!Object.isFrozen(ctx)) throw new Error("ctx not frozen");
            if (!("machine" in ctx)) throw new Error("machine property missing");
            if (Object.keys(ctx).includes("machine")) throw new Error("machine must be non-enumerable");
            if (Object.keys(ctx).includes("reading")) throw new Error("reading must be non-enumerable");
            const serialized = JSON.stringify(ctx);
            if (serialized.includes("machine")) throw new Error("JSON.stringify serialized machine");
            const spread = { ...ctx };
            if ("machine" in spread) throw new Error("spread copied machine");
            log(ctx);
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "outer.js",
        r#"
        export default function (req, ctx, next) {
            const first = ctx.machine;
            const second = ctx.machine;
            if (first !== second) throw new Error("second touch returned different reference");
            if (!Object.isFrozen(first) || !Object.isFrozen(first.pressure) || !Object.isFrozen(first.pressure.cpu)) {
                throw new Error("machine fact not deeply frozen");
            }
            let threwWrite = false;
            try { ctx.machine = {}; } catch { threwWrite = true; }
            if (!threwWrite) throw new Error("ctx.machine was writable");
            let threwNested = false;
            try { first.pressure.cpu.avg10 = 99; } catch { threwNested = true; }
            if (!threwNested) throw new Error("nested machine field was writable");
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner.js",
        r#"
        export default function (req, ctx, next) {
            if (ctx.machine.pressure.cpu.avg10 !== 1.5) {
                throw new Error("unexpected avg10: " + ctx.machine.pressure.cpu.avg10);
            }
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let inspect_chain = Chain::load(tmp.path(), &stems(&["inspect_only"])).unwrap();
    let mut inspect_facts = RecordingFacts::new(&["machine"], |_| {
        panic!("lazy property must not fire when untouched or inspected")
    });
    let eval = inspect_chain.evaluate(&base, &sample_ctx(), &mut inspect_facts, ok_next);
    assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert!(inspect_facts.calls.is_empty());
    assert!(eval.trace.facts.is_empty());

    let touch_chain = Chain::load(tmp.path(), &stems(&["outer", "inner"])).unwrap();
    let mut touch_facts = RecordingFacts::new(&["machine"], |fact| match fact {
        FactKey::Property(name) if name == "machine" => Ok(json!({
            "pressure": { "cpu": { "avg10": 1.5, "avg60": 2.0 }, "io": null, "memory": null },
            "memory_available_bytes": 1024,
            "disk_free_bytes": 2048,
        })),
        other => Err(format!("unexpected fact {other:?}")),
    });
    let eval = touch_chain.evaluate(&base, &sample_ctx(), &mut touch_facts, ok_next);
    assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(
        touch_facts.calls,
        vec![FactKey::Property("machine".to_owned())]
    );
    assert_eq!(
        eval.trace.facts,
        vec![FactKey::Property("machine".to_owned())]
    );
}

fn data_reply(name: &str, error: Option<&str>, value: Value) -> (FactKey, Value) {
    (
        FactKey::Data {
            name: name.to_owned(),
            error: error.map(str::to_owned),
        },
        value,
    )
}

#[test]
fn ctx_data_lists_sources_without_reading_and_reads_each_touched_source_once() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "inspect_data.js",
        r#"
        export default function (req, ctx, next) {
            const data = ctx.data;
            if (Object.getPrototypeOf(data) !== null) throw new Error("ctx.data must have a null prototype");
            if (!Object.isFrozen(data)) throw new Error("ctx.data must be frozen");
            if (Object.keys(ctx).includes("data")) throw new Error("data must be non-enumerable on ctx");
            if (JSON.stringify(ctx).includes("billing")) throw new Error("JSON.stringify(ctx) reached a source");
            const keys = Object.keys(data).join(",");
            if (keys !== "billing,deploys") throw new Error("unexpected keys: " + keys);
            if (!("deploys" in data)) throw new Error("declared source missing");
            if (data.typo !== undefined) throw new Error("undeclared source must be undefined");
            if (data.toString !== undefined) throw new Error("ctx.data must not inherit Object.prototype");
            let threw = false;
            try { data.billing = 1; } catch (err) { threw = err instanceof TypeError; }
            if (!threw) throw new Error("ctx.data.billing was writable");
            log(ctx);
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "outer_data.js",
        r#"
        export default function (req, ctx, next) {
            const first = ctx.data.billing;
            if (first !== ctx.data.billing) throw new Error("second touch returned a different reference");
            if (!Object.isFrozen(first) || !Object.isFrozen(first.value) || !Object.isFrozen(first.value.seats)) {
                throw new Error("data reply not deeply frozen");
            }
            if (first.value.seats[0] !== 3 || first.readAt !== "2026-12-13T11:59:00Z" || first.ageMs !== 60000 || first.error !== null) {
                throw new Error("unexpected billing reply: " + JSON.stringify(first));
            }
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_data.js",
        r#"
        export default function (req, ctx, next) {
            void ctx.data.billing;
            const failed = ctx.data.deploys;
            if (failed.value !== null || failed.readAt !== null || failed.ageMs !== null || failed.error !== "not refreshed yet") {
                throw new Error("unexpected deploys reply: " + JSON.stringify(failed));
            }
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "only_billing.js",
        r#"
        export default function (req, ctx, next) {
            void ctx.data.billing;
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let responder = |fact: &FactKey| match fact {
        FactKey::Data { name, error: None } if name == "billing" => Ok(data_reply(
            "billing",
            None,
            json!({ "value": { "seats": [3] }, "readAt": "2026-12-13T11:59:00Z", "ageMs": 60000, "error": null }),
        )),
        FactKey::Data { name, error: None } if name == "deploys" => Ok(data_reply(
            "deploys",
            Some("not refreshed yet"),
            json!({ "value": null, "readAt": null, "ageMs": null, "error": "not refreshed yet" }),
        )),
        other => Err(format!("unexpected fact {other:?}")),
    };

    let inspect_chain = Chain::load(tmp.path(), &stems(&["inspect_data"])).unwrap();
    let mut inspect_facts = RecordingFacts::with_canonical(&[], |_| {
        panic!("ctx.data must not read a source that is listed but not touched")
    })
    .with_data_sources(&["billing", "deploys"]);
    let eval = inspect_chain.evaluate(&base, &sample_ctx(), &mut inspect_facts, ok_next);
    assert!(
        matches!(eval.outcome, Ok(EvalOutcome::Plan(_))),
        "{:?}",
        eval.outcome
    );
    assert!(inspect_facts.calls.is_empty());
    assert!(eval.trace.facts.is_empty());

    let touch_chain = Chain::load(tmp.path(), &stems(&["outer_data", "inner_data"])).unwrap();
    let mut touch_facts =
        RecordingFacts::with_canonical(&[], responder).with_data_sources(&["billing", "deploys"]);
    let eval = touch_chain.evaluate(&base, &sample_ctx(), &mut touch_facts, ok_next);
    assert!(
        matches!(eval.outcome, Ok(EvalOutcome::Plan(_))),
        "a source read carrying an error is a successful read: {:?}",
        eval.outcome
    );
    assert_eq!(
        touch_facts.calls,
        vec![
            data_reply("billing", None, Value::Null).0,
            data_reply("deploys", None, Value::Null).0,
        ]
    );
    assert_eq!(
        eval.trace.facts,
        vec![
            data_reply("billing", None, Value::Null).0,
            data_reply("deploys", Some("not refreshed yet"), Value::Null).0,
        ]
    );

    let only_chain = Chain::load(tmp.path(), &stems(&["only_billing"])).unwrap();
    let mut only_facts =
        RecordingFacts::with_canonical(&[], responder).with_data_sources(&["billing", "deploys"]);
    let eval = only_chain.evaluate(&base, &sample_ctx(), &mut only_facts, ok_next);
    assert!(matches!(eval.outcome, Ok(EvalOutcome::Plan(_))));
    assert_eq!(
        eval.trace.facts,
        vec![data_reply("billing", None, Value::Null).0]
    );

    let mut no_sources = RecordingFacts::with_canonical(&[], responder);
    let eval = only_chain.evaluate(&base, &sample_ctx(), &mut no_sources, ok_next);
    assert!(matches!(eval.outcome, Ok(EvalOutcome::Plan(_))));
    assert!(no_sources.calls.is_empty());
    assert!(eval.trace.facts.is_empty());
}

#[test]
fn ctx_data_reply_ignores_object_prototype_accessors() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "data_trap.js",
        r#"
        let hits = 0;
        export default function (req, ctx, next) {
            for (const [prop, val] of [
                ["status", "fault"],
                ["needsStack", true],
                ["readAt", "spoofed-read-at"],
                ["ageMs", 1],
                ["error", "spoofed-error"],
                ["typo", "spoofed-source"],
                ["value", "spoofed-value"],
            ]) {
                Object.defineProperty(Object.prototype, prop, {
                    configurable: true,
                    get() {
                        hits += 1;
                        log(`trap-get:${prop}`);
                        return val;
                    },
                    set() {
                        hits += 1;
                        log(`trap-set:${prop}`);
                    },
                });
            }
            if (ctx.data.typo !== undefined) throw new Error("ctx.data inherited a prototype accessor");
            const billing = ctx.data.billing;
            if (billing.value !== 5 || billing.readAt !== null || billing.ageMs !== null || billing.error !== "cache unreadable: boom") {
                throw new Error("unexpected billing reply");
            }
            if (ctx.data.billing !== billing) throw new Error("cached reply changed");
            if (hits !== 0) throw new Error(`prototype accessor fired ${hits} times`);
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let chain = Chain::load(tmp.path(), &stems(&["data_trap"])).unwrap();
    let mut facts = RecordingFacts::with_canonical(&[], |fact| match fact {
        FactKey::Data { name, .. } if name == "billing" => Ok(data_reply(
            "billing",
            Some("cache unreadable: boom"),
            json!({ "value": 5, "readAt": null, "ageMs": null, "error": "cache unreadable: boom" }),
        )),
        other => Err(format!("unexpected fact {other:?}")),
    })
    .with_data_sources(&["billing"]);
    let eval = chain.evaluate(&base, &sample_ctx(), &mut facts, ok_next);
    let outcome = eval
        .outcome
        .unwrap_or_else(|err| panic!("expected accepted plan, got error: {err:?}"));
    assert!(
        matches!(outcome, EvalOutcome::Plan(_)),
        "expected plan, got {outcome:?}"
    );
    assert_eq!(
        facts.calls,
        vec![data_reply("billing", None, Value::Null).0]
    );
}

#[test]
fn ctx_reading_is_frozen_caches_distinct_tuples_and_validates_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "readings.js",
        r#"
        export default function (req, ctx, next) {
            if (typeof ctx.reading !== "function") throw new Error("ctx.reading missing");
            if (!Object.isFrozen(ctx.reading)) throw new Error("ctx.reading not frozen");
            let threwMutate = false;
            try { ctx.reading.extra = 1; } catch { threwMutate = true; }
            if (!threwMutate) throw new Error("ctx.reading accepted extra property");

            const r1 = ctx.reading("ci");
            const r2 = ctx.reading("ci", {});
            const r3 = ctx.reading("ci", { provider: undefined, account: undefined });
            const r4 = ctx.reading("ci", { provider: "claude", account: "work" });
            if (r1 !== "passed" || r2 !== "passed" || r3 !== "passed" || r4 !== "passed") {
                throw new Error("unexpected ci readings");
            }
            const c1 = ctx.reading("ci [main]", { provider: "claude" });
            const c2 = ctx.reading("ci[main]");
            if (c1 !== "failed" || c2 !== "failed") {
                throw new Error("unexpected canonical branch readings");
            }
            const w1 = ctx.reading("window.5h.left", { provider: "claude" });
            const w2 = ctx.reading("window.5h.left", { provider: "claude", account: "work" });
            const w3 = ctx.reading("window.5h.left", { provider: "claude", account: "work" });
            const missing = ctx.reading("pr");
            const missingAgain = ctx.reading("pr");
            if (w1 !== "80" || w2 !== "25" || w3 !== "25" || missing !== null || missingAgain !== null) {
                throw new Error("unexpected readings");
            }

            for (const bad of [
                () => ctx.reading(123),
                () => ctx.reading("ci", null),
                () => ctx.reading("ci", []),
                () => ctx.reading("ci", { bogus: "x" }),
                () => ctx.reading("ci", { provider: 42 }),
                () => ctx.reading("ci", { account: false }),
            ]) {
                let caught = false;
                try { bad(); } catch (err) {
                    if (err instanceof TypeError) caught = true;
                }
                if (!caught) throw new Error("expected TypeError for bad reading args");
            }
            return next(req);
        }
        "#,
    );

    let chain = Chain::load(tmp.path(), &stems(&["readings"])).unwrap();
    let base = SeatRequest::for_profile("claude");
    let mut facts = RecordingFacts::with_canonical(&[], |fact| match fact {
        FactKey::Reading {
            key,
            provider,
            account,
        } => match (key.as_str(), provider.as_deref(), account.as_deref()) {
            ("ci", None, None) => Ok((fact.clone(), json!("passed"))),
            ("ci [main]", None, None) => Ok((
                FactKey::Reading {
                    key: "ci[main]".to_owned(),
                    provider: None,
                    account: None,
                },
                json!("failed"),
            )),
            ("window.5h.left", Some("claude"), None) => Ok((fact.clone(), json!("80"))),
            ("window.5h.left", Some("claude"), Some("work")) => Ok((fact.clone(), json!("25"))),
            ("pr", None, None) => Ok((fact.clone(), Value::Null)),
            _ => Err(format!("unexpected reading {fact:?}")),
        },
        other => Err(format!("unexpected fact {other:?}")),
    });
    let eval = chain.evaluate(&base, &sample_ctx(), &mut facts, ok_next);
    assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    let expected_calls = vec![
        FactKey::Reading {
            key: "ci".to_owned(),
            provider: None,
            account: None,
        },
        FactKey::Reading {
            key: "ci [main]".to_owned(),
            provider: None,
            account: None,
        },
        FactKey::Reading {
            key: "window.5h.left".to_owned(),
            provider: Some("claude".to_owned()),
            account: None,
        },
        FactKey::Reading {
            key: "window.5h.left".to_owned(),
            provider: Some("claude".to_owned()),
            account: Some("work".to_owned()),
        },
        FactKey::Reading {
            key: "pr".to_owned(),
            provider: None,
            account: None,
        },
    ];
    let expected_trace = vec![
        FactKey::Reading {
            key: "ci".to_owned(),
            provider: None,
            account: None,
        },
        FactKey::Reading {
            key: "ci[main]".to_owned(),
            provider: None,
            account: None,
        },
        FactKey::Reading {
            key: "window.5h.left".to_owned(),
            provider: Some("claude".to_owned()),
            account: None,
        },
        FactKey::Reading {
            key: "window.5h.left".to_owned(),
            provider: Some("claude".to_owned()),
            account: Some("work".to_owned()),
        },
        FactKey::Reading {
            key: "pr".to_owned(),
            provider: None,
            account: None,
        },
    ];
    assert_eq!(facts.calls, expected_calls);
    assert_eq!(eval.trace.facts, expected_trace);
}

#[test]
fn fact_trace_records_touch_order_once_across_all_four_outcomes_and_empty_chain() {
    let tmp = tempfile::tempdir().unwrap();
    let touch_snippet = r#"
        void ctx.reading("team.stage");
        void ctx.machine;
        void ctx.count("heavy");
        void ctx.reading("window.5h.left", { provider: "claude", account: "work" });
        void ctx.machine;
        void ctx.count("heavy");
        void ctx.reading("team.stage");
    "#;
    write_file(
        tmp.path(),
        "plan.js",
        &format!("export default (req, ctx, next) => {{ {touch_snippet} return next(req); }};\n"),
    );
    write_file(
        tmp.path(),
        "reject.js",
        &format!(
            "export default (req, ctx, next) => {{ {touch_snippet} return reject('nope'); }};\n"
        ),
    );
    write_file(
        tmp.path(),
        "hold.js",
        &format!(
            "export default (req, ctx, next) => {{ {touch_snippet} return hold('wait', {{ key: 'k' }}); }};\n"
        ),
    );
    write_file(
        tmp.path(),
        "refusal.js",
        &format!("export default (req, ctx, next) => {{ {touch_snippet} return next(req); }};\n"),
    );

    let expected = vec![
        FactKey::Reading {
            key: "team.stage".to_owned(),
            provider: None,
            account: None,
        },
        FactKey::Property("machine".to_owned()),
        FactKey::Count {
            key: "heavy".to_owned(),
            per: None,
        },
        FactKey::Reading {
            key: "window.5h.left".to_owned(),
            provider: Some("claude".to_owned()),
            account: Some("work".to_owned()),
        },
    ];

    let base = SeatRequest::for_profile("claude");
    let make_facts = || {
        RecordingFacts::new(&["machine"], |fact| match fact {
            FactKey::Count { .. } => Ok(json!(2)),
            _ => Ok(json!({ "ok": true })),
        })
    };

    let plan_eval = Chain::load(tmp.path(), &stems(&["plan"]))
        .unwrap()
        .evaluate(&base, &sample_ctx(), &mut make_facts(), ok_next);
    assert!(matches!(plan_eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(plan_eval.trace.facts, expected);

    let reject_eval = Chain::load(tmp.path(), &stems(&["reject"]))
        .unwrap()
        .evaluate(&base, &sample_ctx(), &mut make_facts(), ok_next);
    assert!(matches!(
        reject_eval.outcome.unwrap(),
        EvalOutcome::Reject(_)
    ));
    assert_eq!(reject_eval.trace.facts, expected);

    let hold_eval = Chain::load(tmp.path(), &stems(&["hold"]))
        .unwrap()
        .evaluate(&base, &sample_ctx(), &mut make_facts(), ok_next);
    assert!(matches!(hold_eval.outcome.unwrap(), EvalOutcome::Hold(_)));
    assert_eq!(hold_eval.trace.facts, expected);

    let refusal_eval = Chain::load(tmp.path(), &stems(&["refusal"]))
        .unwrap()
        .evaluate(&base, &sample_ctx(), &mut make_facts(), |_| {
            Err::<ResolvedPlan<String>, _>("resolver failed")
        });
    assert!(matches!(
        refusal_eval.outcome.unwrap(),
        EvalOutcome::Refusal(_)
    ));
    assert_eq!(refusal_eval.trace.facts, expected);

    let mut empty_facts = RecordingFacts::new(&["machine"], |_| {
        panic!("empty chain must never read facts")
    });
    let empty_eval = Chain::empty().evaluate(&base, &sample_ctx(), &mut empty_facts, ok_next);
    assert!(matches!(empty_eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert!(empty_eval.trace.facts.is_empty());
    assert!(empty_facts.calls.is_empty());
}

#[test]
fn fact_reader_errors_are_uncatchable_and_wall_time_applies() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "swallow.js",
        r#"
        export default function (req, ctx, next) {
            try {
                ctx.reading("bogus");
            } catch {}
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "attempt_swallow.js",
        r#"
        export default function (req, ctx, next) {
            attempt(() => {
                ctx.reading("bogus");
                return next(req);
            });
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "slow_fact.js",
        r#"
        export default function (req, ctx, next) {
            void ctx.machine;
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "after_latch.js",
        r#"
        export default function (req, ctx, next) {
            try { next(req); } catch {}
            void ctx.machine;
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    for stem in ["swallow", "attempt_swallow"] {
        let chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let mut failing = RecordingFacts::new(&[], |_| Err("unknown key `bogus`".to_owned()));
        let err = chain
            .evaluate(&base, &sample_ctx(), &mut failing, ok_next)
            .outcome
            .expect_err("host fact error must not be catchable");
        assert!(err.to_string().contains(&format!("{stem}.js")), "{err}");
        assert!(err.location.is_some(), "expected source location: {err:?}");
        assert!(err.message.contains("unknown key `bogus`"), "{err}");
    }

    let short_wall = Limits {
        wall_time: Duration::from_millis(40),
        ..Limits::DEFAULT
    };
    let slow_chain = Chain::load(tmp.path(), &stems(&["slow_fact"])).unwrap();
    let mut slow_facts = RecordingFacts::new(&["machine"], |_| {
        std::thread::sleep(Duration::from_millis(60));
        Ok(json!({}))
    });
    let slow_err = engine::evaluate_chain(
        &slow_chain,
        &base,
        &sample_ctx(),
        &mut slow_facts,
        short_wall,
        ok_next,
    )
    .outcome
    .expect_err("slow fact read must hit wall-time cap");
    assert!(slow_err.to_string().contains("slow_fact.js"), "{slow_err}");
    assert!(
        slow_err.to_string().contains("wall-time limit"),
        "{slow_err}"
    );

    let latch_chain = Chain::load(tmp.path(), &stems(&["after_latch"])).unwrap();
    let mut latch_facts = RecordingFacts::new(&["machine"], |_| {
        panic!("fact read after latched refusal must not execute")
    });
    let latch_eval = latch_chain.evaluate(&base, &sample_ctx(), &mut latch_facts, |_| {
        Err::<ResolvedPlan<String>, _>("refused")
    });
    assert!(matches!(
        latch_eval.outcome.unwrap(),
        EvalOutcome::Refusal(_)
    ));
    assert!(latch_eval.trace.facts.is_empty());
    assert!(latch_facts.calls.is_empty());
}

#[test]
fn custom_fact_properties_register_without_engine_changes() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "custom.js",
        r#"
        export default function (req, ctx, next) {
            if ("agents" in ctx !== true) throw new Error("agents not registered");
            if (ctx.accounts.length !== 1 || ctx.accounts[0].account !== "work") {
                throw new Error("unexpected accounts");
            }
            return next(req);
        }
        "#,
    );

    let chain = Chain::load(tmp.path(), &stems(&["custom"])).unwrap();
    let base = SeatRequest::for_profile("claude");
    let mut facts = RecordingFacts::new(&["accounts", "agents", "machine"], |fact| match fact {
        FactKey::Property(name) if name == "accounts" => Ok(json!([{ "account": "work" }])),
        other => Err(format!("untouched fact fired: {other:?}")),
    });
    let eval = chain.evaluate(&base, &sample_ctx(), &mut facts, ok_next);
    assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(facts.calls, vec![FactKey::Property("accounts".to_owned())]);
    assert_eq!(
        eval.trace.facts,
        vec![FactKey::Property("accounts".to_owned())]
    );
}

#[test]
fn trace_records_chain_next_calls_and_returned_branch_marks_across_attempt_candidates() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "outer.js",
        r#"
        export default function (req, ctx, next) {
            log("outer-start");
            const dropped = attempt(() => next({ ...req, model: "dropped-a" }));
            if (!dropped.plan) throw new Error("expected dropped candidate plan");
            const kept = next({ ...req, model: "kept-b" });
            log("outer-end");
            return note(kept, "outer-note");
        }
        "#,
    );
    write_file(
        tmp.path(),
        "mid.js",
        r#"
        export default function (req, ctx, next) {
            log("mid:" + req.model);
            if (req.model === "dropped-a") {
                const r1 = attempt(() => next({ ...req, account: "a1" }));
                if (!r1.reject) throw new Error("expected a1 reject");
                const p2 = next({ ...req, account: "a2" });
                return note(p2, "mid-dropped-note");
            }
            const p = next({ ...req, account: "b1" });
            return note(p, "mid-kept-note");
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner.js",
        r#"
        export default function (req, ctx, next) {
            log("inner:" + req.model + ":" + req.account);
            if (req.account === "a1") {
                return reject("a1 busy", ["try a2"]);
            }
            const p = next(req);
            return note(p, "inner:" + req.account);
        }
        "#,
    );

    let chain = Chain::load(tmp.path(), &stems(&["outer", "mid", "inner"])).unwrap();
    let base = SeatRequest::for_profile("claude");
    let eval = chain.evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let EvalOutcome::Plan(plan) = eval.outcome.unwrap() else {
        panic!("expected accepted plan");
    };
    assert_eq!(plan.request.model.as_deref(), Some("kept-b"));
    assert_eq!(plan.notes, vec!["inner:b1", "mid-kept-note", "outer-note"]);

    let trace = eval.trace;
    assert_eq!(
        trace.chain,
        vec![
            TraceMiddleware {
                stem: "outer".to_owned(),
                file: tmp.path().join("outer.js"),
            },
            TraceMiddleware {
                stem: "mid".to_owned(),
                file: tmp.path().join("mid.js"),
            },
            TraceMiddleware {
                stem: "inner".to_owned(),
                file: tmp.path().join("inner.js"),
            },
        ]
    );

    let call_summary: Vec<(u64, Option<u64>, &str, bool)> = trace
        .next_calls
        .iter()
        .map(|call| (call.id, call.parent, call.stem.as_str(), call.returned))
        .collect();
    assert_eq!(
        call_summary,
        vec![
            (1, None, "outer", false),
            (2, Some(1), "mid", false),
            (3, Some(1), "mid", false),
            (4, Some(3), "inner", false),
            (5, None, "outer", true),
            (6, Some(5), "mid", true),
            (7, Some(6), "inner", true),
        ]
    );
    assert!(matches!(
        &trace.next_calls[0].outcome,
        TraceOutcome::Plan { plan } if plan.request.model.as_deref() == Some("dropped-a")
            && plan.notes == vec!["inner:a2", "mid-dropped-note"]
    ));
    assert!(matches!(
        &trace.next_calls[1].outcome,
        TraceOutcome::Reject { stem, reason, fixes, .. }
            if stem == "inner" && reason == "a1 busy" && fixes == &vec!["try a2".to_owned()]
    ));
    assert!(matches!(
        &trace.next_calls[3].outcome,
        TraceOutcome::Plan { plan } if plan.notes.is_empty()
    ));
    assert!(matches!(
        &trace.next_calls[4].outcome,
        TraceOutcome::Plan { plan }
            if plan.request.model.as_deref() == Some("kept-b")
                && plan.notes == vec!["inner:b1", "mid-kept-note"]
    ));
    assert!(matches!(
        &trace.result,
        TraceOutcome::Plan { plan }
            if plan.request.model.as_deref() == Some("kept-b")
                && plan.notes == vec!["inner:b1", "mid-kept-note", "outer-note"]
    ));

    let log_summary: Vec<(&str, &str, Option<u64>, bool)> = trace
        .logs
        .iter()
        .map(|entry| {
            (
                entry.stem.as_str(),
                entry.message.as_str(),
                entry.next_call,
                entry.returned,
            )
        })
        .collect();
    assert_eq!(
        log_summary,
        vec![
            ("outer", "outer-start", None, true),
            ("mid", "mid:dropped-a", Some(1), false),
            ("inner", "inner:dropped-a:a1", Some(2), false),
            ("inner", "inner:dropped-a:a2", Some(3), false),
            ("mid", "mid:kept-b", Some(5), true),
            ("inner", "inner:kept-b:b1", Some(6), true),
            ("outer", "outer-end", None, true),
        ]
    );
}

#[test]
fn trace_covers_reject_hold_refusal_and_fault_preserving_logs_facts_and_calls() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "outer_try.js",
        r#"
        export default function (req, ctx, next) {
            log("outer");
            attempt(() => next({ ...req, model: "probe" }));
            return next({ ...req, model: "final" });
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_reject.js",
        r#"
        export default function (req, ctx, next) {
            void ctx.machine;
            log("inner:" + req.model);
            if (req.model === "probe") return next(req);
            return reject("policy denied", ["pick another"]);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_hold.js",
        r#"
        export default function (req, ctx, next) {
            void ctx.reading("team.stage");
            log("holding:" + req.model);
            if (req.model === "probe") return next(req);
            return hold("cooldown active", { key: "cool-1" });
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_refuse.js",
        r#"
        export default function (req, ctx, next) {
            void ctx.machine;
            log("refusing:" + req.model);
            return next({ ...req, account: "work" });
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_fault.js",
        r#"
        export default function (req, ctx, next) {
            void ctx.machine;
            log("before-fault:" + req.model);
            if (req.model === "probe") return next(req);
            throw new Error("boom in inner");
        }
        "#,
    );
    write_file(
        tmp.path(),
        "seventeen.js",
        r#"
        export default function (req, ctx, next) {
            log("start-loop");
            let plan;
            for (let i = 0; i < 17; i++) {
                plan = next({ ...req, model: "m" + i });
            }
            return plan;
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let make_facts = || RecordingFacts::new(&["machine"], |_| Ok(json!({ "ok": true })));

    let reject_chain = Chain::load(tmp.path(), &stems(&["outer_try", "inner_reject"])).unwrap();
    let reject_eval = reject_chain.evaluate(&base, &sample_ctx(), &mut make_facts(), ok_next);
    assert!(matches!(
        reject_eval.outcome.unwrap(),
        EvalOutcome::Reject(_)
    ));
    assert_eq!(reject_eval.trace.chain.len(), 2);
    assert_eq!(reject_eval.trace.next_calls.len(), 3);
    assert!(reject_eval.trace.next_calls.iter().all(|c| !c.returned));
    assert!(matches!(
        &reject_eval.trace.next_calls[2].outcome,
        TraceOutcome::Reject { stem, reason, fixes, .. }
            if stem == "inner_reject" && reason == "policy denied" && fixes == &vec!["pick another".to_owned()]
    ));
    assert!(matches!(
        &reject_eval.trace.result,
        TraceOutcome::Reject { stem, reason, .. }
            if stem == "inner_reject" && reason == "policy denied"
    ));
    assert_eq!(
        reject_eval
            .trace
            .logs
            .iter()
            .map(|l| (l.message.as_str(), l.next_call, l.returned))
            .collect::<Vec<_>>(),
        vec![
            ("outer", None, false),
            ("inner:probe", Some(1), false),
            ("inner:final", Some(3), false),
        ]
    );
    assert_eq!(
        reject_eval.trace.facts,
        vec![FactKey::Property("machine".to_owned())]
    );

    let hold_chain = Chain::load(tmp.path(), &stems(&["outer_try", "inner_hold"])).unwrap();
    let hold_eval = hold_chain.evaluate(&base, &sample_ctx(), &mut make_facts(), ok_next);
    assert!(matches!(hold_eval.outcome.unwrap(), EvalOutcome::Hold(_)));
    assert_eq!(hold_eval.trace.next_calls.len(), 3);
    assert!(hold_eval.trace.next_calls.iter().all(|c| !c.returned));
    assert!(matches!(
        &hold_eval.trace.next_calls[2].outcome,
        TraceOutcome::Hold { stem, reason, key, .. }
            if stem == "inner_hold" && reason == "cooldown active" && key == "cool-1"
    ));
    assert!(matches!(
        &hold_eval.trace.result,
        TraceOutcome::Hold { stem, reason, key, .. }
            if stem == "inner_hold" && reason == "cooldown active" && key == "cool-1"
    ));
    assert_eq!(
        hold_eval.trace.facts,
        vec![FactKey::Reading {
            key: "team.stage".to_owned(),
            provider: None,
            account: None,
        }]
    );

    let refusal_chain = Chain::load(tmp.path(), &stems(&["outer_try", "inner_refuse"])).unwrap();
    let refusal_eval = refusal_chain.evaluate(&base, &sample_ctx(), &mut make_facts(), |req| {
        if req.model.as_deref() == Some("probe") {
            return ok_next(req);
        }
        Err("account rejected".to_owned())
    });
    assert!(matches!(
        refusal_eval.outcome.unwrap(),
        EvalOutcome::Refusal(_)
    ));
    assert_eq!(refusal_eval.trace.next_calls.len(), 4);
    assert!(refusal_eval.trace.next_calls.iter().all(|c| !c.returned));
    assert!(matches!(
        &refusal_eval.trace.result,
        TraceOutcome::Refusal { message, changes, .. }
            if message == "account rejected" && changes.len() == 2
    ));
    assert!(matches!(
        &refusal_eval.trace.next_calls[3].outcome,
        TraceOutcome::Refusal { message, changes, .. }
            if message == "account rejected" && changes.len() == 2
    ));
    assert_eq!(
        refusal_eval.trace.facts,
        vec![FactKey::Property("machine".to_owned())]
    );

    let fault_chain = Chain::load(tmp.path(), &stems(&["outer_try", "inner_fault"])).unwrap();
    let fault_eval = fault_chain.evaluate(&base, &sample_ctx(), &mut make_facts(), ok_next);
    let err = fault_eval.outcome.expect_err("expected inner fault");
    assert!(err.message.contains("boom in inner"), "{err}");
    assert_eq!(fault_eval.trace.chain.len(), 2);
    assert_eq!(fault_eval.trace.next_calls.len(), 3);
    assert!(fault_eval.trace.next_calls.iter().all(|c| !c.returned));
    assert!(matches!(
        &fault_eval.trace.next_calls[2].outcome,
        TraceOutcome::Fault { stem, message, location, .. }
            if stem.as_deref() == Some("inner_fault")
                && message.contains("boom in inner")
                && location.is_some()
    ));
    assert!(matches!(
        &fault_eval.trace.result,
        TraceOutcome::Fault { stem, message, location, .. }
            if stem.as_deref() == Some("inner_fault")
                && message.contains("boom in inner")
                && location.is_some()
    ));
    assert_eq!(
        fault_eval
            .trace
            .logs
            .iter()
            .map(|l| (l.message.as_str(), l.next_call, l.returned))
            .collect::<Vec<_>>(),
        vec![
            ("outer", None, false),
            ("before-fault:probe", Some(1), false),
            ("before-fault:final", Some(3), false),
        ]
    );
    assert_eq!(
        fault_eval.trace.facts,
        vec![FactKey::Property("machine".to_owned())]
    );

    let cap_chain = Chain::load(tmp.path(), &stems(&["seventeen"])).unwrap();
    let cap_eval = cap_chain.evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let cap_err = cap_eval.outcome.expect_err("expected 17th call cap fault");
    assert!(cap_err.message.contains("16 `next` calls"), "{cap_err}");
    assert_eq!(cap_eval.trace.next_calls.len(), 17);
    assert!(matches!(
        &cap_eval.trace.next_calls[16].outcome,
        TraceOutcome::Fault { message, .. } if message.contains("16 `next` calls")
    ));
    assert!(matches!(
        &cap_eval.trace.result,
        TraceOutcome::Fault { message, .. } if message.contains("16 `next` calls")
    ));
    assert_eq!(cap_eval.trace.logs.len(), 1);
    assert!(!cap_eval.trace.logs[0].returned);
}

#[test]
fn trace_json_round_trips_all_variants_and_omits_ctx_prompt_and_handle() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "plan_mw.js",
        r#"
        export default function (req, ctx, next) {
            void ctx.machine;
            void ctx.reading("window.5h.left", { provider: "claude", account: "work" });
            void ctx.count("heavy");
            void ctx.data.billing;
            void ctx.data.ledger;
            log("picked model");
            return note(next({ ...req, model: "opus" }), "rerouted");
        }
        "#,
    );

    let mut ctx = sample_ctx();
    ctx["seat"]["prompt"] = json!("PROMPT_SENTINEL_VALUE");
    ctx["launch"]["cwd"] = json!("/tmp/CTX_SENTINEL_VALUE");

    let chain = Chain::load(tmp.path(), &stems(&["plan_mw"])).unwrap();
    let base = SeatRequest::for_profile("claude");
    let mut facts = RecordingFacts::with_canonical(&["machine"], |fact| match fact {
        FactKey::Count { .. } => Ok((fact.clone(), json!(3))),
        FactKey::Data { name, .. } if name == "billing" => Ok(data_reply(
            "billing",
            Some("exited with status 3"),
            json!({ "value": "CTX_SENTINEL_VALUE", "error": "exited with status 3" }),
        )),
        _ => Ok((fact.clone(), json!({ "sentinel": "CTX_SENTINEL_VALUE" }))),
    })
    .with_data_sources(&["billing", "ledger"]);
    let eval = chain.evaluate(&base, &ctx, &mut facts, |req| {
        let mut fields = sample_fields(req);
        fields.readiness = PlanReadiness::No(PlanUnavailableReason::Exhausted);
        fields.passes = vec![
            PlanPass {
                model: "haiku".to_owned(),
                reason: PlanPassReason::Unavailable(PlanUnavailableReason::DailyCap),
            },
            PlanPass {
                model: "broken".to_owned(),
                reason: PlanPassReason::Unbuildable {
                    error: "missing binary".to_owned(),
                },
            },
        ];
        Ok::<_, String>(ResolvedPlan {
            fields,
            handle: "HANDLE_SENTINEL_VALUE".to_owned(),
        })
    });
    assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));

    let encoded = serde_json::to_string(&eval.trace).unwrap();
    assert!(!encoded.contains("PROMPT_SENTINEL_VALUE"), "{encoded}");
    assert!(!encoded.contains("CTX_SENTINEL_VALUE"), "{encoded}");
    assert!(!encoded.contains("HANDLE_SENTINEL_VALUE"), "{encoded}");

    let decoded: EvalTrace = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, eval.trace);

    let json_val: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(json_val["result"]["kind"], "plan");
    assert_eq!(json_val["result"]["plan"]["ready"], "no");
    assert_eq!(json_val["result"]["plan"]["reason"], "exhausted");
    assert_eq!(json_val["result"]["plan"]["notes"], json!(["rerouted"]));
    assert_eq!(json_val["facts"][0]["kind"], "property");
    assert_eq!(json_val["facts"][0]["name"], "machine");
    assert_eq!(json_val["facts"][1]["kind"], "reading");
    assert_eq!(json_val["facts"][1]["key"], "window.5h.left");
    assert_eq!(json_val["facts"][1]["provider"], "claude");
    assert_eq!(json_val["facts"][1]["account"], "work");
    assert_eq!(json_val["facts"][2]["kind"], "count");
    assert_eq!(json_val["facts"][2]["key"], "heavy");
    assert_eq!(
        json_val["facts"][3],
        json!({ "kind": "data", "name": "billing", "error": "exited with status 3" })
    );
    assert_eq!(
        json_val["facts"][4],
        json!({ "kind": "data", "name": "ledger" })
    );
    assert_eq!(json_val["logs"][0]["next_call"], Value::Null);
    assert_eq!(json_val["logs"][0]["returned"], true);
}

#[test]
fn validate_label_key_enforces_non_empty_no_control_chars_and_utf8_byte_cap() {
    assert!(validate_label_key("heavy").is_ok());
    assert!(validate_label_key("acct:work").is_ok());
    assert!(validate_label_key(" has spaces ").is_ok());
    assert!(validate_label_key(&"a".repeat(128)).is_ok());
    assert!(validate_label_key(&"é".repeat(64)).is_ok());

    for bad in [
        "",
        "\0",
        "bad\nkey",
        "bad\tkey",
        "bad\x7fkey",
        "bad\u{0085}key",
        "bad\u{009f}key",
    ] {
        assert!(
            validate_label_key(bad).is_err(),
            "expected invalid label key {bad:?} to fail"
        );
    }
    assert!(validate_label_key(&"a".repeat(129)).is_err());
    assert!(validate_label_key(&"é".repeat(65)).is_err());
}

#[test]
fn label_helper_builds_frozen_sorted_unique_labels_across_layers_and_drops_discarded_candidates() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "outer.js",
        r#"
        export default function (req, ctx, next) {
            const dropped = label(next({ ...req, model: "sonnet" }), "dropped-only");
            if (!Array.isArray(dropped.labels) || !Object.isFrozen(dropped.labels)) {
                throw new Error("dropped.labels must be a frozen array");
            }
            const inner = next(req);
            if (JSON.stringify(inner.labels) !== JSON.stringify(["acct:work", "heavy"])) {
                throw new Error("outer must see inner sorted unique labels: " + JSON.stringify(inner.labels));
            }
            const withNote = note(inner, "kept note");
            if (JSON.stringify(withNote.labels) !== JSON.stringify(["acct:work", "heavy"])) {
                throw new Error("note must preserve labels: " + JSON.stringify(withNote.labels));
            }
            const labeled = label(label(withNote, "beta"), "heavy");
            if (inner.labels.length !== 2) {
                throw new Error("label must not mutate original plan");
            }
            if (!Object.isFrozen(labeled) || !Object.isFrozen(labeled.labels)) {
                throw new Error("labeled plan and labels array must be frozen");
            }
            if (JSON.stringify(labeled.labels) !== JSON.stringify(["acct:work", "beta", "heavy"])) {
                throw new Error("unexpected outer labels: " + JSON.stringify(labeled.labels));
            }
            if (JSON.stringify(labeled.notes) !== JSON.stringify(["kept note"])) {
                throw new Error("label must preserve notes: " + JSON.stringify(labeled.notes));
            }
            return labeled;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner.js",
        r#"
        export default function (req, ctx, next) {
            const base = next(req);
            if (!Array.isArray(base.labels) || base.labels.length !== 0 || !Object.isFrozen(base.labels)) {
                throw new Error("initial plan.labels must be empty frozen array");
            }
            const first = label(base, "heavy");
            const second = label(first, "acct:work");
            const dup = label(second, "heavy");
            return dup;
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let empty_eval = Chain::empty().evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let EvalOutcome::Plan(empty_plan) = empty_eval.outcome.unwrap() else {
        panic!("expected empty chain plan");
    };
    assert!(empty_plan.labels.is_empty());
    assert_eq!(empty_plan.plan_json().unwrap()["labels"], json!([]));
    assert!(matches!(
        &empty_eval.trace.result,
        TraceOutcome::Plan { plan } if plan.labels.is_empty()
    ));

    let chain = Chain::load(tmp.path(), &stems(&["outer", "inner"])).unwrap();
    let eval = chain.evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let EvalOutcome::Plan(plan) = eval.outcome.unwrap() else {
        panic!("expected plan");
    };
    let expected: std::collections::BTreeSet<String> = ["acct:work", "beta", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(plan.labels, expected);
    assert_eq!(plan.notes, vec!["kept note"]);
    assert_eq!(
        plan.plan_json().unwrap()["labels"],
        json!(["acct:work", "beta", "heavy"])
    );
    assert!(matches!(
        &eval.trace.result,
        TraceOutcome::Plan { plan: trace_plan } if trace_plan.labels == expected
    ));
}

#[test]
fn label_helper_rejects_invalid_keys_fake_or_foreign_plans_and_top_level_calls() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "top_level.js",
        "label({}, 'heavy');\nexport default (req, _ctx, next) => next(req);\n",
    );
    let top_err = Chain::load(tmp.path(), &stems(&["top_level"]))
        .expect_err("top-level label must fail load");
    assert!(top_err.to_string().contains("top_level.js"), "{top_err}");
    assert!(
        top_err.message.contains("only be called inside"),
        "{top_err}"
    );

    write_file(
        tmp.path(),
        "catches_type_error.js",
        r#"
        export default function (req, _ctx, next) {
            const p = next(req);
            let caught = null;
            try {
                label(p, "");
            } catch (e) {
                caught = e;
            }
            if (!(caught instanceof TypeError)) {
                throw new Error("expected TypeError, got " + caught);
            }
            return label(p, " spaced key ");
        }
        "#,
    );
    let base = SeatRequest::for_profile("claude");
    let catch_chain = Chain::load(tmp.path(), &stems(&["catches_type_error"])).unwrap();
    let EvalOutcome::Plan(plan) = catch_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .unwrap()
    else {
        panic!("expected plan after caught TypeError");
    };
    assert_eq!(
        plan.labels,
        [" spaced key "].into_iter().map(str::to_owned).collect()
    );

    for (stem, script) in [
        (
            "bad_non_string",
            "export default (req, _ctx, next) => label(next(req), 42);\n",
        ),
        (
            "bad_empty",
            "export default (req, _ctx, next) => label(next(req), '');\n",
        ),
        (
            "bad_ascii_ctrl",
            "export default (req, _ctx, next) => label(next(req), 'a\\nb');\n",
        ),
        (
            "bad_unicode_ctrl",
            "export default (req, _ctx, next) => label(next(req), 'a\\u0085b');\n",
        ),
        (
            "bad_utf8_len",
            "export default (req, _ctx, next) => label(next(req), 'é'.repeat(65));\n",
        ),
        (
            "bad_fake_plan",
            "export default (req, _ctx, next) => { next(req); return label({}, 'heavy'); };\n",
        ),
    ] {
        write_file(tmp.path(), &format!("{stem}.js"), script);
        let chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let err = chain
            .evaluate(&base, &sample_ctx(), &mut (), ok_next)
            .outcome
            .expect_err(&format!("{stem} must fail"));
        assert!(err.to_string().contains(&format!("{stem}.js:1")), "{err}");
    }

    write_file(
        tmp.path(),
        "capture_foreign.js",
        r#"
        let saved = null;
        export default function (req, _ctx, next) {
            if (saved === null) {
                saved = next(req);
                return saved;
            }
            next(req);
            return label(saved, "heavy");
        }
        "#,
    );
    write_file(
        tmp.path(),
        "calls_twice.js",
        r#"
        export default function (req, _ctx, next) {
            next(req);
            return next(req);
        }
        "#,
    );
    let foreign_chain =
        Chain::load(tmp.path(), &stems(&["calls_twice", "capture_foreign"])).unwrap();
    let foreign_err = foreign_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect_err("labeling a plan from another invocation must fail");
    assert!(
        foreign_err.to_string().contains("capture_foreign.js"),
        "{foreign_err}"
    );
}

#[test]
fn label_helper_charges_engine_heap_cap() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "label_ascii.js",
        r#"
        export default function (req, _ctx, next) {
            let p = next(req);
            const pad = "a".repeat(56);
            for (let i = 0; i < 200; i++) {
                p = label(p, String(i).padStart(8, "0") + pad);
            }
            return p;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "label_utf8.js",
        r#"
        export default function (req, _ctx, next) {
            let p = next(req);
            const pad = "\u00e9".repeat(56);
            for (let i = 0; i < 200; i++) {
                p = label(p, String(i).padStart(8, "0") + pad);
            }
            return p;
        }
        "#,
    );
    let ascii_chain = Chain::load(tmp.path(), &stems(&["label_ascii"])).unwrap();
    let utf8_chain = Chain::load(tmp.path(), &stems(&["label_utf8"])).unwrap();
    let base = SeatRequest::for_profile("claude");

    let mut lo = 1usize;
    let mut hi = Limits::DEFAULT.memory;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let limits = Limits {
            memory: mid,
            ..Limits::DEFAULT
        };
        if engine::evaluate_chain(&ascii_chain, &base, &sample_ctx(), &mut (), limits, ok_next)
            .outcome
            .is_ok()
        {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let cap = lo + (256 << 10);
    let limits = Limits {
        memory: cap,
        ..Limits::DEFAULT
    };
    engine::evaluate_chain(&ascii_chain, &base, &sample_ctx(), &mut (), limits, ok_next)
        .outcome
        .expect("64-byte ASCII labels must fit under baseline cap + 256 KiB");
    let err = engine::evaluate_chain(&utf8_chain, &base, &sample_ctx(), &mut (), limits, ok_next)
        .outcome
        .expect_err("120-byte UTF-8 labels must exceed cap via host label byte charge");
    assert!(err.to_string().contains("label_utf8.js"), "{err}");
    assert!(err.message.contains("memory"), "{err}");
}

#[test]
fn count_helper_is_non_enumerable_frozen_caches_per_key_and_validates_keys() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "untouched.js",
        r#"
        export default function (req, ctx, next) {
            const desc = Object.getOwnPropertyDescriptor(ctx, "count");
            if (!desc || desc.enumerable || desc.configurable || desc.writable) {
                throw new Error("bad count descriptor: " + JSON.stringify(desc));
            }
            if (typeof ctx.count !== "function" || !Object.isFrozen(ctx.count)) {
                throw new Error("ctx.count must be a frozen function");
            }
            if (Object.keys(ctx).includes("count") || JSON.stringify(ctx).includes("count")) {
                throw new Error("count must not be enumerable");
            }
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "counts.js",
        r#"
        export default function (req, ctx, next) {
            const a1 = ctx.count("heavy");
            const a2 = ctx.count("heavy");
            const b1 = ctx.count("acct:work");
            const c1 = ctx.count(" spaced ");
            const c2 = ctx.count(" spaced ");
            if (a1 !== 2 || a2 !== 2 || b1 !== 0 || c1 !== 1 || c2 !== 1) {
                throw new Error(`unexpected counts: ${a1},${a2},${b1},${c1},${c2}`);
            }
            for (const bad of [
                () => ctx.count(),
                () => ctx.count(123),
                () => ctx.count(null),
                () => ctx.count(undefined),
                () => ctx.count({}),
                () => ctx.count(["heavy"]),
                () => ctx.count(""),
                () => ctx.count("\0"),
                () => ctx.count("a\nb"),
                () => ctx.count("a\u0085b"),
                () => ctx.count("é".repeat(65)),
                () => ctx.count("a".repeat(129)),
            ]) {
                let caught = null;
                try {
                    bad();
                } catch (err) {
                    caught = err;
                }
                if (!(caught instanceof TypeError)) {
                    throw new Error("expected TypeError for bad ctx.count arg, got " + caught);
                }
            }
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "bad_count_key.js",
        "export default (req, ctx, next) => { ctx.count(''); return next(req); };\n",
    );
    write_file(
        tmp.path(),
        "bad_count_type.js",
        "export default (req, ctx, next) => { ctx.count(42); return next(req); };\n",
    );
    write_file(
        tmp.path(),
        "swallow_fault.js",
        r#"
        export default function (req, ctx, next) {
            try { ctx.count("heavy"); } catch {}
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "attempt_fault.js",
        r#"
        export default function (req, ctx, next) {
            attempt(() => {
                ctx.count("heavy");
                return next(req);
            });
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "after_latch.js",
        r#"
        export default function (req, ctx, next) {
            try { next(req); } catch {}
            ctx.count("heavy");
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    let untouched = Chain::load(tmp.path(), &stems(&["untouched"])).unwrap();
    let mut untouched_facts = RecordingFacts::new(&[], |_| {
        panic!("untouched ctx.count must not invoke FactReader")
    });
    let untouched_eval = untouched.evaluate(&base, &sample_ctx(), &mut untouched_facts, ok_next);
    assert!(matches!(
        untouched_eval.outcome.unwrap(),
        EvalOutcome::Plan(_)
    ));
    assert!(untouched_eval.trace.facts.is_empty());

    let counts = Chain::load(tmp.path(), &stems(&["counts"])).unwrap();
    let mut count_facts = RecordingFacts::new(&[], |fact| match fact {
        FactKey::Count { key, per: None } => match key.as_str() {
            "heavy" => Ok(json!(2)),
            "acct:work" => Ok(json!(0)),
            " spaced " => Ok(json!(1)),
            other => Err(format!("unexpected count key `{other}`")),
        },
        other => Err(format!("unexpected fact {other:?}")),
    });
    let counts_eval = counts.evaluate(&base, &sample_ctx(), &mut count_facts, ok_next);
    assert!(matches!(counts_eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    let expected_keys = vec![
        FactKey::Count {
            key: "heavy".to_owned(),
            per: None,
        },
        FactKey::Count {
            key: "acct:work".to_owned(),
            per: None,
        },
        FactKey::Count {
            key: " spaced ".to_owned(),
            per: None,
        },
    ];
    assert_eq!(count_facts.calls, expected_keys);
    assert_eq!(counts_eval.trace.facts, expected_keys);

    for stem in ["bad_count_key", "bad_count_type"] {
        let bad_chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let mut bad_facts = RecordingFacts::new(&[], |_| {
            panic!("invalid ctx.count key must fail before FactReader")
        });
        let eval = bad_chain.evaluate(&base, &sample_ctx(), &mut bad_facts, ok_next);
        let err = eval.outcome.expect_err(&format!("{stem} must fail"));
        assert!(err.to_string().contains(&format!("{stem}.js:1")), "{err}");
        assert!(eval.trace.facts.is_empty());
        assert!(bad_facts.calls.is_empty());
    }

    for stem in ["swallow_fault", "attempt_fault"] {
        let fault_chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let mut failing = RecordingFacts::new(&[], |_| Err("count census fault".to_owned()));
        let err = fault_chain
            .evaluate(&base, &sample_ctx(), &mut failing, ok_next)
            .outcome
            .expect_err("host count error must not be catchable");
        assert!(err.to_string().contains(&format!("{stem}.js")), "{err}");
        assert!(err.location.is_some(), "expected source location: {err:?}");
        assert!(err.message.contains("count census fault"), "{err}");
    }

    let latch_chain = Chain::load(tmp.path(), &stems(&["after_latch"])).unwrap();
    let mut latch_facts = RecordingFacts::new(&[], |_| {
        panic!("ctx.count after latched refusal must not execute")
    });
    let latch_eval = latch_chain.evaluate(&base, &sample_ctx(), &mut latch_facts, |_| {
        Err::<ResolvedPlan<String>, _>("refused")
    });
    assert!(matches!(
        latch_eval.outcome.unwrap(),
        EvalOutcome::Refusal(_)
    ));
    assert!(latch_eval.trace.facts.is_empty());
    assert!(latch_facts.calls.is_empty());
}

#[test]
fn limit_helper_validates_arguments_ownership_and_top_level_calls() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "top_level.js",
        "limit({}, 'heavy', 1);\nexport default (req, _ctx, next) => next(req);\n",
    );
    let top_err = Chain::load(tmp.path(), &stems(&["top_level"]))
        .expect_err("top-level limit must fail load");
    assert!(top_err.to_string().contains("top_level.js"), "{top_err}");
    assert!(
        top_err.message.contains("only be called inside"),
        "{top_err}"
    );

    write_file(
        tmp.path(),
        "inspect_and_catch.js",
        r#"
        export default function (req, _ctx, next) {
            const desc = Object.getOwnPropertyDescriptor(globalThis, "limit");
            if (!desc || desc.enumerable || typeof desc.value !== "function") {
                throw new Error("bad limit descriptor: " + JSON.stringify(desc));
            }
            if (Object.keys(globalThis).includes("limit")) {
                throw new Error("limit must not be enumerable");
            }
            const p = next(req);
            if (!Array.isArray(p.limits) || p.limits.length !== 0 || !Object.isFrozen(p.limits)) {
                throw new Error("initial plan.limits must be empty frozen array");
            }
            for (const [labelName, badCall] of [
                ["non-string key", () => limit(p, 42, 1)],
                ["empty key", () => limit(p, "", 1)],
                ["ascii ctrl key", () => limit(p, "a\nb", 1)],
                ["unicode ctrl key", () => limit(p, "a\u0085b", 1)],
                ["long utf8 key", () => limit(p, "é".repeat(65), 1)],
                ["missing max", () => limit(p, "heavy")],
                ["string max", () => limit(p, "heavy", "2")],
                ["null max", () => limit(p, "heavy", null)],
                ["bool max", () => limit(p, "heavy", true)],
                ["nan max", () => limit(p, "heavy", NaN)],
                ["inf max", () => limit(p, "heavy", Infinity)],
                ["neg inf max", () => limit(p, "heavy", -Infinity)],
                ["negative max", () => limit(p, "heavy", -1)],
                ["fractional max", () => limit(p, "heavy", 1.5)],
                ["above u32 max", () => limit(p, "heavy", 4294967296)],
                ["null options", () => limit(p, "heavy", 1, null)],
                ["array options", () => limit(p, "heavy", 1, [])],
                ["string options", () => limit(p, "heavy", 1, "busy")],
                ["map options", () => limit(p, "heavy", 1, new Map())],
                ["date options", () => limit(p, "heavy", 1, new Date(0))],
                ["blank reason", () => limit(p, "heavy", 1, { reason: "   " })],
                ["empty reason", () => limit(p, "heavy", 1, { reason: "" })],
                ["non-string reason", () => limit(p, "heavy", 1, { reason: 9 })],
                ["fake plan", () => limit({}, "heavy", 1)],
            ]) {
                let caught = null;
                try {
                    badCall();
                } catch (err) {
                    caught = err;
                }
                if (!(caught instanceof TypeError)) {
                    throw new Error(`${labelName}: expected TypeError, got ${caught}`);
                }
            }
            let unknownErr = null;
            try {
                limit(p, "heavy", 1, { bogus: "1h" });
            } catch (err) {
                unknownErr = err;
            }
            if (!(unknownErr instanceof TypeError) || !unknownErr.message.includes("bogus")) {
                throw new Error(`expected TypeError naming bogus, got ${unknownErr}`);
            }
            for (const [perLabel, badPer] of [
                ["zero", "0s"],
                ["zero bare", "0"],
                ["over 30d", "31d"],
                ["over 30d secs", "2592001s"],
                ["huge overflow", "9999999999999999999d"],
                ["sub-second", "500ms"],
                ["unsupported unit", "1w"],
                ["empty", ""],
                ["number", 60],
                ["null", null],
                ["object", {}],
            ]) {
                let perErr = null;
                try {
                    limit(p, "heavy", 1, { per: badPer });
                } catch (err) {
                    perErr = err;
                }
                if (!(perErr instanceof TypeError) || !perErr.message.includes("1s") || !perErr.message.includes("30d")) {
                    throw new Error(`${perLabel}: expected TypeError naming 1s and 30d, got ${perErr}`);
                }
            }
            const emptyOpts = limit(p, "heavy", 4294967295, {});
            const nullProtoOpts = Object.create(null);
            nullProtoOpts.reason = "explicit";
            const withNullProto = limit(emptyOpts, "other", 1, nullProtoOpts);
            const withUndefPer = limit(withNullProto, "undef-reason", 2, { reason: undefined, per: undefined });
            return limit(withUndefPer, "heavy", 3, { per: "60m" });
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let chain = Chain::load(tmp.path(), &stems(&["inspect_and_catch"])).unwrap();
    let mut facts = RecordingFacts::with_count_parts(&[], |_| {
        Ok(LabelCount {
            external: 0,
            earlier_seats: 0,
        })
    });
    let eval = chain.evaluate(&base, &sample_ctx(), &mut facts, ok_next);
    let EvalOutcome::Plan(plan) = eval.outcome.unwrap() else {
        panic!("expected plan after caught TypeErrors");
    };
    let one_hour = LimitWindow::parse("1h").unwrap();
    assert_eq!(
        plan.limits,
        vec![
            PlanLimit {
                key: "heavy".to_owned(),
                max: u32::MAX,
                per: None,
                file: tmp.path().join("inspect_and_catch.js"),
                reason: None,
            },
            PlanLimit {
                key: "heavy".to_owned(),
                max: 3,
                per: Some(one_hour),
                file: tmp.path().join("inspect_and_catch.js"),
                reason: None,
            },
            PlanLimit {
                key: "other".to_owned(),
                max: 1,
                per: None,
                file: tmp.path().join("inspect_and_catch.js"),
                reason: Some("explicit".to_owned()),
            },
            PlanLimit {
                key: "undef-reason".to_owned(),
                max: 2,
                per: None,
                file: tmp.path().join("inspect_and_catch.js"),
                reason: None,
            },
        ]
    );
    assert_eq!(
        facts.calls,
        vec![
            FactKey::Count {
                key: "heavy".to_owned(),
                per: None,
            },
            FactKey::Count {
                key: "other".to_owned(),
                per: None,
            },
            FactKey::Count {
                key: "undef-reason".to_owned(),
                per: None,
            },
            FactKey::Count {
                key: "heavy".to_owned(),
                per: Some("1h".to_owned()),
            },
        ]
    );

    for (stem, script, expect_substr) in [
        (
            "bad_neg",
            "export default (req, _ctx, next) => limit(next(req), 'heavy', -1);\n",
            "TypeError",
        ),
        (
            "bad_frac",
            "export default (req, _ctx, next) => limit(next(req), 'heavy', 1.25);\n",
            "TypeError",
        ),
        (
            "bad_over_u32",
            "export default (req, _ctx, next) => limit(next(req), 'heavy', 4294967296);\n",
            "TypeError",
        ),
        (
            "bad_opt_unknown",
            "export default (req, _ctx, next) => limit(next(req), 'heavy', 2, { bogus: '1h' });\n",
            "bogus",
        ),
        (
            "bad_per_zero",
            "export default (req, _ctx, next) => limit(next(req), 'heavy', 2, { per: '0s' });\n",
            "1s",
        ),
        (
            "bad_per_over",
            "export default (req, _ctx, next) => limit(next(req), 'heavy', 2, { per: '31d' });\n",
            "30d",
        ),
        (
            "bad_empty_key",
            "export default (req, _ctx, next) => limit(next(req), '', 2);\n",
            "TypeError",
        ),
    ] {
        write_file(tmp.path(), &format!("{stem}.js"), script);
        let bad_chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let mut untouched = RecordingFacts::with_count_parts(&[], |_| {
            panic!("invalid limit call must fail before FactReader")
        });
        let eval = bad_chain.evaluate(&base, &sample_ctx(), &mut untouched, ok_next);
        let err = eval.outcome.expect_err(&format!("{stem} must fail"));
        assert!(err.to_string().contains(&format!("{stem}.js:1")), "{err}");
        assert!(
            err.message.contains(expect_substr),
            "{stem}: expected {expect_substr:?} in {err}"
        );
        assert!(eval.trace.facts.is_empty());
    }

    write_file(
        tmp.path(),
        "capture_foreign.js",
        r#"
        let saved = null;
        export default function (req, _ctx, next) {
            if (saved === null) {
                saved = next(req);
                return saved;
            }
            next(req);
            return limit(saved, "heavy", 2);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "calls_twice.js",
        "export default (req, _ctx, next) => { next(req); return next(req); };\n",
    );
    let foreign_chain =
        Chain::load(tmp.path(), &stems(&["calls_twice", "capture_foreign"])).unwrap();
    let foreign_err = foreign_chain
        .evaluate(&base, &sample_ctx(), &mut (), ok_next)
        .outcome
        .expect_err("limiting a plan from another invocation must fail");
    assert!(
        foreign_err.to_string().contains("capture_foreign.js"),
        "{foreign_err}"
    );
}

#[test]
fn limit_helper_reject_vs_hold_boundaries_and_custom_reason() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "gate_default.js",
        r#"
        export default function (req, ctx, next) {
            return limit(next(req), ctx.seat.role, Number(req.model));
        }
        "#,
    );
    write_file(
        tmp.path(),
        "gate_custom.js",
        r#"
        export default function (req, ctx, next) {
            return limit(next(req), ctx.seat.role, Number(req.model), { reason: "custom cap reason" });
        }
        "#,
    );

    let default_chain = Chain::load(tmp.path(), &stems(&["gate_default"])).unwrap();
    let custom_chain = Chain::load(tmp.path(), &stems(&["gate_custom"])).unwrap();
    let gate_default_file = tmp.path().join("gate_default.js");
    let gate_custom_file = tmp.path().join("gate_custom.js");

    let run = |chain: &Chain, key: &str, max: u32, count: LabelCount| {
        let mut req = SeatRequest::for_profile("claude");
        req.model = Some(max.to_string());
        let mut ctx = sample_ctx();
        ctx["seat"]["role"] = json!(key);
        let mut facts = RecordingFacts::with_count_parts(&[], move |_| Ok(count));
        chain.evaluate(&req, &ctx, &mut facts, ok_next)
    };

    let cases = [
        (
            "max-zero-empty",
            0,
            LabelCount {
                external: 0,
                earlier_seats: 0,
            },
            "reject:limit `heavy` allows at most 0, but this launch needs at least 1 seat",
        ),
        (
            "max-zero-busy",
            0,
            LabelCount {
                external: 5,
                earlier_seats: 0,
            },
            "reject:limit `heavy` allows at most 0, but this launch needs at least 1 seat",
        ),
        (
            "intra-exceeds-max-even-when-external-zero",
            2,
            LabelCount {
                external: 0,
                earlier_seats: 2,
            },
            "reject:limit `heavy` allows at most 2, but this launch needs at least 3 seats",
        ),
        (
            "intra-exceeds-max-wins-over-external",
            2,
            LabelCount {
                external: 4,
                earlier_seats: 2,
            },
            "reject:limit `heavy` allows at most 2, but this launch needs at least 3 seats",
        ),
        (
            "external-plus-intra-at-cap-holds",
            2,
            LabelCount {
                external: 1,
                earlier_seats: 1,
            },
            "hold:limit:heavy:limit `heavy` reached (2/2 running)",
        ),
        (
            "external-alone-above-cap-holds",
            2,
            LabelCount {
                external: 5,
                earlier_seats: 0,
            },
            "hold:limit:heavy:limit `heavy` reached (5/2 running)",
        ),
        (
            "exact-fit-with-intra-accepts",
            2,
            LabelCount {
                external: 0,
                earlier_seats: 1,
            },
            "plan:2",
        ),
        (
            "exact-fit-with-external-accepts",
            2,
            LabelCount {
                external: 1,
                earlier_seats: 0,
            },
            "plan:2",
        ),
    ];

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (name, max, count, want) in cases {
        let eval = run(&default_chain, "heavy", max, count);
        let got = match eval.outcome.unwrap() {
            EvalOutcome::Plan(plan) => {
                assert!(plan.labels.contains("heavy"), "{name}: auto-label missing");
                format!("plan:{}", plan.limits[0].max)
            }
            EvalOutcome::Hold(hold) => {
                assert_eq!(hold.stem, "gate_default", "{name}");
                assert_eq!(hold.file, gate_default_file, "{name}");
                format!("hold:{}:{}", hold.key, hold.reason)
            }
            EvalOutcome::Reject(reject) => {
                assert_eq!(reject.stem, "gate_default", "{name}");
                assert_eq!(reject.file, gate_default_file, "{name}");
                assert_eq!(reject.fixes.len(), 1, "{name}: expected actionable fix");
                assert!(
                    reject.fixes[0].contains(&gate_default_file.display().to_string()),
                    "{name}: fix must name file: {:?}",
                    reject.fixes
                );
                assert!(
                    reject.fixes[0].contains("heavy"),
                    "{name}: fix must name key: {:?}",
                    reject.fixes
                );
                assert_eq!(
                    reject.fixes[0].contains("launch fewer seats"),
                    max != 0,
                    "{name}: a zero limit offers no fewer seats: {:?}",
                    reject.fixes
                );
                format!("reject:{}", reject.reason)
            }
            other => panic!("{name}: unexpected outcome {other:?}"),
        };
        actual.push((name, got));
        expected.push((name, want.to_owned()));
    }
    assert_eq!(actual, expected);

    let custom_reject = run(
        &custom_chain,
        "heavy",
        0,
        LabelCount {
            external: 0,
            earlier_seats: 0,
        },
    )
    .outcome
    .unwrap();
    let EvalOutcome::Reject(reject) = custom_reject else {
        panic!("expected custom reject, got {custom_reject:?}");
    };
    assert_eq!(reject.reason, "custom cap reason");
    assert_eq!(reject.file, gate_custom_file);
    assert!(
        reject.fixes.len() == 1
            && reject.fixes[0].contains(&gate_custom_file.display().to_string())
            && reject.fixes[0].contains("heavy"),
        "custom reject must still provide U1 fix: {:?}",
        reject.fixes
    );

    let custom_hold = run(
        &custom_chain,
        "heavy",
        1,
        LabelCount {
            external: 1,
            earlier_seats: 0,
        },
    )
    .outcome
    .unwrap();
    let EvalOutcome::Hold(hold) = custom_hold else {
        panic!("expected custom hold, got {custom_hold:?}");
    };
    assert_eq!(hold.key, "limit:heavy");
    assert_eq!(hold.reason, "custom cap reason");
}

#[test]
fn limit_helper_builds_frozen_sorted_tightest_limits_chains_and_drops_discarded() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "outer.js",
        r#"
        export default function (req, _ctx, next) {
            const heldInner = attempt(() => next({ ...req, model: "inner-hold" }));
            if (!heldInner.hold || heldInner.hold.key !== "limit:busy" || !heldInner.hold.reason.includes("2/2 running")) {
                throw new Error("expected inner limit hold, got " + JSON.stringify(heldInner));
            }
            const rejectedInner = attempt(() => next({ ...req, model: "inner-reject" }));
            if (!rejectedInner.reject || rejectedInner.reject.fixes.length !== 1) {
                throw new Error("expected inner limit reject, got " + JSON.stringify(rejectedInner));
            }
            const heldSame = attempt(() => limit(next({ ...req, model: "plain" }), "busy", 2));
            if (!heldSame.hold || heldSame.hold.key !== "limit:busy") {
                throw new Error("expected same-layer limit hold, got " + JSON.stringify(heldSame));
            }
            const rejectedSame = attempt(() => limit(next({ ...req, model: "plain" }), "zero-same", 0));
            if (!rejectedSame.reject || rejectedSame.reject.fixes.length !== 1) {
                throw new Error("expected same-layer limit reject, got " + JSON.stringify(rejectedSame));
            }
            const dropped = attempt(() => limit(next({ ...req, model: "plain" }), "dropped-key", 5));
            if (!dropped.plan || dropped.plan.limits.length !== 1) {
                throw new Error("expected dropped plan in attempt");
            }
            const inner = next(req);
            if (!Object.isFrozen(inner.limits) || !Object.isFrozen(inner.limits[0])) {
                throw new Error("inner.limits must be deeply frozen");
            }
            if (JSON.stringify(inner.limits) !== JSON.stringify([
                { key: "alpha", max: 2 },
                { key: "beta", max: 5 },
            ])) {
                throw new Error("unexpected inner limits: " + JSON.stringify(inner.limits));
            }
            const looser = limit(inner, "alpha", 9, { reason: "outer looser" });
            const tighter = limit(looser, "beta", 3, { reason: "outer tighter" });
            const extra = note(limit(tighter, "gamma", 4), "chained");
            if (inner.limits[1].max !== 5 || inner.limits.length !== 2) {
                throw new Error("limit must not mutate original plan");
            }
            if (JSON.stringify(extra.limits) !== JSON.stringify([
                { key: "alpha", max: 2 },
                { key: "beta", max: 3 },
                { key: "gamma", max: 4 },
            ])) {
                throw new Error("unexpected outer limits: " + JSON.stringify(extra.limits));
            }
            if (JSON.stringify(extra.labels) !== JSON.stringify(["alpha", "beta", "gamma"])) {
                throw new Error("unexpected outer labels: " + JSON.stringify(extra.labels));
            }
            return extra;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner.js",
        r#"
        export default function (req, _ctx, next) {
            if (req.model === "inner-hold") {
                return limit(next(req), "busy", 2);
            }
            if (req.model === "inner-reject") {
                return limit(next(req), "zero-inner", 0);
            }
            if (req.model === "plain") {
                return next(req);
            }
            const base = next(req);
            return limit(limit(label(base, "alpha"), "beta", 5, { reason: "inner beta" }), "alpha", 2, { reason: "inner alpha" });
        }
        "#,
    );
    write_file(
        tmp.path(),
        "swallow_same_hold.js",
        r#"
        export default function (req, _ctx, next) {
            const p = next(req);
            try { limit(p, "busy", 2); } catch {}
            return p;
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let empty_eval = Chain::empty().evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let EvalOutcome::Plan(empty_plan) = empty_eval.outcome.unwrap() else {
        panic!("expected empty plan");
    };
    assert!(empty_plan.limits.is_empty());
    assert_eq!(empty_plan.plan_json().unwrap()["limits"], json!([]));

    let make_facts = || {
        RecordingFacts::with_count_parts(&[], |key| {
            let external = if key == "busy" { 2 } else { 0 };
            Ok(LabelCount {
                external,
                earlier_seats: 0,
            })
        })
    };

    let chain = Chain::load(tmp.path(), &stems(&["outer", "inner"])).unwrap();
    let mut facts = make_facts();
    let eval = chain.evaluate(&base, &sample_ctx(), &mut facts, ok_next);
    let EvalOutcome::Plan(plan) = eval.outcome.unwrap() else {
        panic!("expected accepted plan");
    };
    assert_eq!(
        plan.labels,
        ["alpha", "beta", "gamma"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    assert_eq!(plan.notes, vec!["chained"]);
    assert_eq!(
        plan.limits,
        vec![
            PlanLimit {
                key: "alpha".to_owned(),
                max: 2,
                per: None,
                file: tmp.path().join("inner.js"),
                reason: Some("inner alpha".to_owned()),
            },
            PlanLimit {
                key: "beta".to_owned(),
                max: 3,
                per: None,
                file: tmp.path().join("outer.js"),
                reason: Some("outer tighter".to_owned()),
            },
            PlanLimit {
                key: "gamma".to_owned(),
                max: 4,
                per: None,
                file: tmp.path().join("outer.js"),
                reason: None,
            },
        ]
    );
    assert_eq!(
        plan.plan_json().unwrap()["limits"],
        json!([
            { "key": "alpha", "max": 2 },
            { "key": "beta", "max": 3 },
            { "key": "gamma", "max": 4 },
        ])
    );
    assert!(matches!(
        &eval.trace.result,
        TraceOutcome::Plan { plan: trace_plan }
            if trace_plan.limits
                == vec![
                    TraceLimit { key: "alpha".to_owned(), max: 2, per: None },
                    TraceLimit { key: "beta".to_owned(), max: 3, per: None },
                    TraceLimit { key: "gamma".to_owned(), max: 4, per: None },
                ]
    ));

    let swallow_chain = Chain::load(tmp.path(), &stems(&["swallow_same_hold"])).unwrap();
    let mut swallow_facts = make_facts();
    let swallow_eval = swallow_chain.evaluate(&base, &sample_ctx(), &mut swallow_facts, ok_next);
    assert!(matches!(
        swallow_eval.outcome.unwrap(),
        EvalOutcome::Hold(HoldOutcome { ref key, .. }) if key == "limit:busy"
    ));
}

#[test]
fn limit_helper_records_count_fact_once_and_honors_host_latch_and_fault() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "mixed_touch.js",
        r#"
        export default function (req, ctx, next) {
            let p = next(req);
            p = limit(p, "first", 5);
            if (ctx.count("first") !== 2) throw new Error("expected first=2");
            if (ctx.count("second") !== 1) throw new Error("expected second=1");
            p = limit(p, "second", 4);
            p = limit(p, "first", 3);
            return p;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "after_latch_cached.js",
        r#"
        export default function (req, ctx, next) {
            const saved = next({ ...req, model: "ok" });
            if (ctx.count("heavy") !== 0) throw new Error("expected heavy=0");
            try { next({ ...req, model: "refuse" }); } catch {}
            return limit(saved, "heavy", 5);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "swallow_fault.js",
        r#"
        export default function (req, _ctx, next) {
            const p = next(req);
            try { limit(p, "heavy", 2); } catch {}
            return p;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "attempt_fault.js",
        r#"
        export default function (req, _ctx, next) {
            attempt(() => limit(next(req), "heavy", 2));
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");

    let mixed_chain = Chain::load(tmp.path(), &stems(&["mixed_touch"])).unwrap();
    let mut mixed_facts = RecordingFacts::with_count_parts(&[], |key| match key {
        "first" => Ok(LabelCount {
            external: 1,
            earlier_seats: 1,
        }),
        "second" => Ok(LabelCount {
            external: 1,
            earlier_seats: 0,
        }),
        other => Err(format!("unexpected key `{other}`")),
    });
    let mixed_eval = mixed_chain.evaluate(&base, &sample_ctx(), &mut mixed_facts, ok_next);
    assert!(matches!(mixed_eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    let expected_facts = vec![
        FactKey::Count {
            key: "first".to_owned(),
            per: None,
        },
        FactKey::Count {
            key: "second".to_owned(),
            per: None,
        },
    ];
    assert_eq!(mixed_facts.calls, expected_facts);
    assert_eq!(mixed_eval.trace.facts, expected_facts);

    let after_latch = Chain::load(tmp.path(), &stems(&["after_latch_cached"])).unwrap();
    let mut latch_facts = RecordingFacts::with_count_parts(&[], |_| {
        Ok(LabelCount {
            external: 0,
            earlier_seats: 0,
        })
    });
    let latch_eval = after_latch.evaluate(&base, &sample_ctx(), &mut latch_facts, |req| {
        if req.model.as_deref() == Some("refuse") {
            return Err("refused".to_owned());
        }
        ok_next(req)
    });
    assert!(matches!(
        latch_eval.outcome.unwrap(),
        EvalOutcome::Refusal(_)
    ));

    for stem in ["swallow_fault", "attempt_fault"] {
        let fault_chain = Chain::load(tmp.path(), &stems(&[stem])).unwrap();
        let mut failing =
            RecordingFacts::with_count_parts(&[], |_| Err("limit census fault".to_owned()));
        let err = fault_chain
            .evaluate(&base, &sample_ctx(), &mut failing, ok_next)
            .outcome
            .expect_err("host count error in limit must not be catchable");
        assert!(err.to_string().contains(&format!("{stem}.js")), "{err}");
        assert!(err.location.is_some(), "expected source location: {err:?}");
        assert!(err.message.contains("limit census fault"), "{err}");
    }
}

#[test]
fn limit_helper_charges_engine_heap_cap() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "limit_short_reason.js",
        r#"
        export default function (req, _ctx, next) {
            let p = next(req);
            const reason = "r".repeat(16);
            for (let i = 0; i < 160; i++) {
                p = limit(p, "k" + String(i).padStart(4, "0"), 10, { reason });
            }
            return p;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "limit_long_reason.js",
        r#"
        export default function (req, _ctx, next) {
            let p = next(req);
            const reason = "r".repeat(2048);
            for (let i = 0; i < 160; i++) {
                p = limit(p, "k" + String(i).padStart(4, "0"), 10, { reason });
            }
            return p;
        }
        "#,
    );
    let short_chain = Chain::load(tmp.path(), &stems(&["limit_short_reason"])).unwrap();
    let long_chain = Chain::load(tmp.path(), &stems(&["limit_long_reason"])).unwrap();
    let base = SeatRequest::for_profile("claude");

    let mut lo = 1usize;
    let mut hi = Limits::DEFAULT.memory;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let limits = Limits {
            memory: mid,
            ..Limits::DEFAULT
        };
        if engine::evaluate_chain(&short_chain, &base, &sample_ctx(), &mut (), limits, ok_next)
            .outcome
            .is_ok()
        {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let cap = lo + (256 << 10);
    let limits = Limits {
        memory: cap,
        ..Limits::DEFAULT
    };
    engine::evaluate_chain(&short_chain, &base, &sample_ctx(), &mut (), limits, ok_next)
        .outcome
        .expect("short-reason limits must fit under baseline cap + 256 KiB");
    let err = engine::evaluate_chain(&long_chain, &base, &sample_ctx(), &mut (), limits, ok_next)
        .outcome
        .expect_err("long-reason limits must exceed cap via host limit byte charge");
    assert!(err.to_string().contains("limit_long_reason.js"), "{err}");
    assert!(err.message.contains("memory"), "{err}");
}

#[test]
fn limit_helper_skips_reject_and_hold_when_not_enforced_and_accepts_negative_zero() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "reissue.js",
        r#"
        export default function (req, ctx, next) {
            const seen = ctx.count("heavy");
            let p = limit(next(req), "heavy", 1);
            p = limit(p, "zero", -0);
            if (!Object.is(p.limits.find(entry => entry.key === "zero").max, 0)) {
                throw new Error("negative zero must normalize to +0");
            }
            return note(p, `count=${seen}`);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "neg_zero.js",
        "export default (req, _ctx, next) => limit(next(req), 'zero', -0);\n",
    );

    let base = SeatRequest::for_profile("claude");
    let reissue_chain = Chain::load(tmp.path(), &stems(&["reissue"])).unwrap();
    let mut non_enforced = RecordingFacts::with_count_parts(&[], |key| match key {
        "heavy" => Ok(LabelCount {
            external: 2,
            earlier_seats: 1,
        }),
        "zero" => Ok(LabelCount {
            external: 0,
            earlier_seats: 0,
        }),
        other => Err(format!("unexpected key `{other}`")),
    })
    .with_enforce_limits(false);
    let eval = reissue_chain.evaluate(&base, &sample_ctx(), &mut non_enforced, ok_next);
    let EvalOutcome::Plan(plan) = eval.outcome.unwrap() else {
        panic!("non-enforced limit must neither reject nor hold");
    };
    assert_eq!(plan.notes, vec!["count=3"]);
    assert_eq!(
        plan.labels,
        ["heavy", "zero"].into_iter().map(str::to_owned).collect()
    );
    assert_eq!(
        plan.limits,
        vec![
            PlanLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: None,
                file: tmp.path().join("reissue.js"),
                reason: None,
            },
            PlanLimit {
                key: "zero".to_owned(),
                max: 0,
                per: None,
                file: tmp.path().join("reissue.js"),
                reason: None,
            },
        ]
    );
    assert_eq!(
        non_enforced.calls,
        vec![
            FactKey::Count {
                key: "heavy".to_owned(),
                per: None,
            },
            FactKey::Count {
                key: "zero".to_owned(),
                per: None,
            },
        ]
    );

    let neg_zero_chain = Chain::load(tmp.path(), &stems(&["neg_zero"])).unwrap();
    let mut enforced = RecordingFacts::with_count_parts(&[], |_| {
        Ok(LabelCount {
            external: 0,
            earlier_seats: 0,
        })
    });
    let neg_zero_eval = neg_zero_chain.evaluate(&base, &sample_ctx(), &mut enforced, ok_next);
    assert!(matches!(
        neg_zero_eval.outcome.unwrap(),
        EvalOutcome::Reject(RejectOutcome { ref reason, .. })
            if reason == "limit `zero` allows at most 0, but this launch needs at least 1 seat"
    ));
}

#[test]
fn host_replies_ignore_object_prototype_reentrancy_setters() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "outer_ok.js",
        r#"
        let hits = 0;
        let currentPlan = null;
        function installTrap(prop, getterValue) {
            Object.defineProperty(Object.prototype, prop, {
                configurable: true,
                get() {
                    hits += 1;
                    log(`trap-get:${prop}`);
                    return getterValue;
                },
                set() {
                    hits += 1;
                    log(`trap-set:${prop}`);
                    if (currentPlan !== null) {
                        limit(currentPlan, "trap-key", 1);
                    }
                },
            });
        }
        for (const [prop, val] of [
            ["status", "fault"],
            ["invId", 999],
            ["planId", 999],
            ["needsStack", true],
            ["message", "spoofed-msg"],
            ["req", null],
            ["plan", null],
            ["key", "spoofed-key"],
            ["provider", "spoofed-provider"],
            ["account", "spoofed-account"],
        ]) {
            installTrap(prop, val);
        }
        export default function (req, ctx, next) {
            installTrap("value", "spoofed-value");
            const p = next({ ...req, model: "outer" });
            currentPlan = p;
            const n = note(p, "noted");
            const l = label(n, "tagged");
            const lim = limit(l, "capped", 5);
            if (ctx.flag !== true) throw new Error(`unexpected flag: ${ctx.flag}`);
            if (ctx.count("capped") !== 1) throw new Error(`unexpected count: ${ctx.count("capped")}`);
            const r = ctx.reading("window.5h");
            if (r !== 42) throw new Error(`unexpected reading: ${r}`);
            for (const bad of [
                () => label(p, ""),
                () => limit(p, "", 1),
                () => ctx.count(""),
            ]) {
                let threw = false;
                try {
                    bad();
                } catch (err) {
                    threw = err instanceof TypeError;
                }
                if (!threw) throw new Error("expected TypeError for empty key");
            }
            const probed = attempt(() => next({ ...req, model: "probe" }));
            if (!probed.plan || probed.plan.model !== "probe") {
                throw new Error(`unexpected attempt result: ${JSON.stringify(probed)}`);
            }
            const held = attempt(() => limit(next({ ...req, model: "hold-me" }), "full", 1));
            if (!held.hold || held.hold.key !== "limit:full") {
                throw new Error(`unexpected hold result: ${JSON.stringify(held)}`);
            }
            const rejected = attempt(() => limit(next({ ...req, model: "reject-me" }), "zero", 0));
            if (!rejected.reject) {
                throw new Error(`unexpected reject result: ${JSON.stringify(rejected)}`);
            }
            const refused = attempt(() => next({ ...req, model: "refuse" }));
            if (!refused.refusal) {
                throw new Error(`unexpected refusal result: ${JSON.stringify(refused)}`);
            }
            const swallowed = attempt(() => {
                const kept = next({ ...req, model: "kept" });
                try {
                    next({ ...req, model: "refuse" });
                } catch {}
                try {
                    ctx.count("after-latch");
                } catch {}
                try {
                    void ctx.second;
                } catch {}
                return kept;
            });
            if (!swallowed.refusal) {
                throw new Error(`unexpected swallowed latch result: ${JSON.stringify(swallowed)}`);
            }
            if (hits !== 0) throw new Error(`prototype trap fired ${hits} times`);
            return lim;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner_ok.js",
        r#"
        export default function (req, _ctx, next) {
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "fact_fault.js",
        r#"
        for (const [prop, val] of [
            ["status", "ok"],
            ["needsStack", true],
            ["message", "spoofed"],
        ]) {
            Object.defineProperty(Object.prototype, prop, {
                configurable: true,
                get() {
                    log(`trap-get:${prop}`);
                    return val;
                },
                set() {
                    log(`trap-set:${prop}`);
                },
            });
        }
        export default function (req, ctx, next) {
            void ctx.broken;
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "invalid_next_fault.js",
        r#"
        for (const prop of ["status", "needsStack"]) {
            Object.defineProperty(Object.prototype, prop, {
                configurable: true,
                get() {
                    log(`trap-get:${prop}`);
                    return true;
                },
                set() {
                    log(`trap-set:${prop}`);
                },
            });
        }
        export default function (_req, _ctx, next) {
            return next(123);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "derive_fault_needs_stack.js",
        r#"
        for (const prop of ["status", "needsStack", "planId"]) {
            Object.defineProperty(Object.prototype, prop, {
                configurable: true,
                get() {
                    log(`trap-get:${prop}`);
                    return true;
                },
                set() {
                    log(`trap-set:${prop}`);
                },
            });
        }
        export default function (req, _ctx, next) {
            const p = next(req);
            return limit(p, "boom", 5);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "latched_exit.js",
        r#"
        Object.defineProperty(Object.prototype, "status", {
            configurable: true,
            get() {
                log("trap-get:status");
                return "plan";
            },
            set() {
                log("trap-set:status");
            },
        });
        Object.defineProperty(Object.prototype, "planId", {
            configurable: true,
            get() {
                log("trap-get:planId");
                return 1;
            },
            set() {
                log("trap-set:planId");
            },
        });
        export default function (req, _ctx, next) {
            const p = next(req);
            return limit(p, "full", 1);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "dynamic_import_eval.js",
        r#"
        export default function (req, _ctx, next) {
            delete Error.prototype.message;
            Object.defineProperty(Object.prototype, "message", {
                configurable: true,
                set() {
                    log("reentered-from-resolve");
                },
            });
            import("./nope.js").catch(() => {});
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "load_attempt_trap.js",
        r#"
        Object.defineProperty(Object.prototype, "status", {
            configurable: true,
            get() {
                return "ok";
            },
            set() {},
        });
        attempt(() => null);
        export default function (req, _ctx, next) {
            return next(req);
        }
        "#,
    );
    write_file(
        tmp.path(),
        "load_dynamic_import_trap.js",
        r#"
        delete Error.prototype.message;
        Object.defineProperty(Object.prototype, "message", {
            configurable: true,
            set() {
                Date.now();
            },
        });
        import("./nope.js");
        export default function (req, _ctx, next) {
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let mut actual = Vec::new();
    let expected = vec![
        (
            "outer_ok",
            "plan:outer:default:noted:capped,tagged:capped=5".to_owned(),
        ),
        ("fact_fault", "err:fact boom:traps=0".to_owned()),
        (
            "invalid_next_fault",
            "err:invalid request passed to `next`: expected a request object, got int:traps=0"
                .to_owned(),
        ),
        (
            "derive_fault_needs_stack",
            "err:count boom:traps=0".to_owned(),
        ),
        ("latched_exit", "hold:limit:full:traps=0".to_owned()),
        (
            "dynamic_import_eval",
            format!("err:{}", loader::DYNAMIC_IMPORT_MSG),
        ),
        (
            "load_attempt_trap",
            "err:`attempt` can only be called inside a middleware".to_owned(),
        ),
        (
            "load_dynamic_import_trap",
            format!("err:{}", loader::DYNAMIC_IMPORT_MSG),
        ),
    ];

    let trap_logs = |eval: &Evaluation<String, String>| {
        eval.trace
            .logs
            .iter()
            .filter(|entry| entry.message.starts_with("trap-"))
            .map(|entry| entry.message.clone())
            .collect::<Vec<_>>()
    };

    let outer_chain = Chain::load(tmp.path(), &stems(&["outer_ok", "inner_ok"])).unwrap();
    let mut ok_facts = RecordingFacts::with_canonical(&["flag", "second"], |fact| match fact {
        FactKey::Property(name) if name == "flag" => Ok((fact.clone(), json!(true))),
        FactKey::Property(name) if name == "second" => Ok((fact.clone(), json!(2))),
        FactKey::Reading { key, .. } if key == "window.5h" => Ok((fact.clone(), json!(42))),
        FactKey::Count { key, per: None } if key == "capped" => Ok((fact.clone(), json!(1))),
        FactKey::Count { key, per: None } if key == "full" => Ok((fact.clone(), json!(1))),
        FactKey::Count { key, per: None } if key == "zero" => Ok((fact.clone(), json!(0))),
        FactKey::Count { key, per: None } if key == "after-latch" => Ok((fact.clone(), json!(0))),
        other => Err(format!("unexpected fact {other:?}")),
    });
    let outer_eval = outer_chain.evaluate(&base, &sample_ctx(), &mut ok_facts, |req| {
        if req.model.as_deref() == Some("refuse") {
            return Err("refused".to_owned());
        }
        ok_next(req)
    });
    let outer_got = match outer_eval.outcome {
        Ok(EvalOutcome::Plan(plan)) => {
            let labels: Vec<&str> = plan.labels.iter().map(String::as_str).collect();
            let limits: Vec<String> = plan
                .limits
                .iter()
                .map(|entry| format!("{}={}", entry.key, entry.max))
                .collect();
            format!(
                "plan:{}:{}:{}:{}",
                plan.handle,
                plan.notes.join(","),
                labels.join(","),
                limits.join(",")
            )
        }
        other => format!("other:{other:?}"),
    };
    actual.push(("outer_ok", outer_got));

    let fact_fault_chain = Chain::load(tmp.path(), &stems(&["fact_fault"])).unwrap();
    let mut failing_facts = RecordingFacts::new(&["broken"], |_| Err("fact boom".to_owned()));
    let fact_fault_eval =
        fact_fault_chain.evaluate(&base, &sample_ctx(), &mut failing_facts, ok_next);
    let fact_fault_traps = trap_logs(&fact_fault_eval).len();
    let fact_fault_got = match fact_fault_eval.outcome {
        Err(err) => format!("err:{}:traps={fact_fault_traps}", err.message),
        Ok(other) => format!("ok:{other:?}"),
    };
    actual.push(("fact_fault", fact_fault_got));

    let invalid_chain = Chain::load(tmp.path(), &stems(&["invalid_next_fault"])).unwrap();
    let invalid_eval = invalid_chain.evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let invalid_traps = trap_logs(&invalid_eval).len();
    let invalid_got = match invalid_eval.outcome {
        Err(err) => format!("err:{}:traps={invalid_traps}", err.message),
        Ok(other) => format!("ok:{other:?}"),
    };
    actual.push(("invalid_next_fault", invalid_got));

    let derive_fault_chain =
        Chain::load(tmp.path(), &stems(&["derive_fault_needs_stack"])).unwrap();
    let mut failing_counts =
        RecordingFacts::with_count_parts(&[], |_| Err("count boom".to_owned()));
    let derive_fault_eval =
        derive_fault_chain.evaluate(&base, &sample_ctx(), &mut failing_counts, ok_next);
    let derive_fault_traps = trap_logs(&derive_fault_eval).len();
    let derive_fault_got = match derive_fault_eval.outcome {
        Err(err) => format!("err:{}:traps={derive_fault_traps}", err.message),
        Ok(other) => format!("ok:{other:?}"),
    };
    actual.push(("derive_fault_needs_stack", derive_fault_got));

    let latched_chain = Chain::load(tmp.path(), &stems(&["latched_exit"])).unwrap();
    let mut full_counts = RecordingFacts::with_count_parts(&[], |_| {
        Ok(LabelCount {
            external: 1,
            earlier_seats: 0,
        })
    });
    let latched_eval = latched_chain.evaluate(&base, &sample_ctx(), &mut full_counts, ok_next);
    let latched_traps = trap_logs(&latched_eval).len();
    let latched_got = match latched_eval.outcome {
        Ok(EvalOutcome::Hold(hold)) => format!("hold:{}:traps={latched_traps}", hold.key),
        other => format!("other:{other:?}"),
    };
    actual.push(("latched_exit", latched_got));

    let dyn_chain = Chain::load(tmp.path(), &stems(&["dynamic_import_eval"])).unwrap();
    let dyn_eval = dyn_chain.evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let dyn_got = match dyn_eval.outcome {
        Err(err) => format!("err:{}", err.message),
        Ok(other) => format!("ok:{other:?}"),
    };
    actual.push(("dynamic_import_eval", dyn_got));

    let load_attempt_got = match Chain::load(tmp.path(), &stems(&["load_attempt_trap"])) {
        Err(err) => format!("err:{}", err.message),
        Ok(_) => "ok".to_owned(),
    };
    actual.push(("load_attempt_trap", load_attempt_got));

    let load_dyn_got = match Chain::load(tmp.path(), &stems(&["load_dynamic_import_trap"])) {
        Err(err) => format!("err:{}", err.message),
        Ok(_) => "ok".to_owned(),
    };
    actual.push(("load_dynamic_import_trap", load_dyn_got));

    assert_eq!(actual, expected);
}

#[test]
fn host_replies_ignore_object_prototype_plan_id_forgery() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "outer.js",
        r#"
        const seen = [];
        Object.defineProperty(Object.prototype, "planId", {
            configurable: true,
            get() {
                seen.push("get:planId");
                return 1;
            },
            set(value) {
                seen.push(`set:planId=${value}`);
            },
        });
        export default function (req, _ctx, next) {
            const p = next(req);
            if (p.model !== "second") {
                throw new Error(`expected model second, got ${p.model}`);
            }
            if (seen.length !== 0) {
                throw new Error(`planId accessor fired: ${seen.join(", ")}`);
            }
            return p;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "inner.js",
        r#"
        export default function (req, _ctx, next) {
            const first = next({ ...req, model: "first" });
            if (first.model !== "first") throw new Error("expected first");
            const second = next({ ...req, model: "second" });
            const noted = note(second, "from-second");
            const labeled = label(noted, "second-label");
            const limited = limit(labeled, "second-label", 4);
            if (limited.notes.length !== 1 || limited.labels.length !== 1 || limited.limits.length !== 1) {
                throw new Error(`derived plan lost metadata: ${JSON.stringify(limited)}`);
            }
            return limited;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "status_spoof.js",
        r#"
        Object.defineProperty(Object.prototype, "status", {
            configurable: true,
            get() {
                return "fault";
            },
            set() {},
        });
        export default function (req, _ctx, next) {
            return next({ ...req, model: "real" });
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let chain = Chain::load(tmp.path(), &stems(&["outer", "inner"])).unwrap();
    let eval = chain.evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let outcome = eval
        .outcome
        .unwrap_or_else(|err| panic!("expected accepted plan, got error: {err:?}"));
    let EvalOutcome::Plan(plan) = outcome else {
        panic!("expected accepted plan, got {outcome:?}");
    };
    assert_eq!(plan.handle, "second:default");
    assert_eq!(plan.request.model.as_deref(), Some("second"));
    assert_eq!(plan.notes, vec!["from-second"]);
    assert_eq!(
        plan.labels,
        ["second-label"].into_iter().map(str::to_owned).collect()
    );
    assert_eq!(plan.limits.len(), 1, "limits: {:?}", plan.limits);
    assert_eq!(plan.limits[0].key, "second-label");
    assert_eq!(plan.limits[0].max, 4);

    let spoof_chain = Chain::load(tmp.path(), &stems(&["status_spoof"])).unwrap();
    let spoof_eval = spoof_chain.evaluate(&base, &sample_ctx(), &mut (), ok_next);
    let spoof_outcome = spoof_eval
        .outcome
        .unwrap_or_else(|err| panic!("expected plan despite status getter, got error: {err:?}"));
    let EvalOutcome::Plan(spoof_plan) = spoof_outcome else {
        panic!("expected plan despite status getter, got {spoof_outcome:?}");
    };
    assert_eq!(spoof_plan.handle, "real:default");
}

#[test]
fn reading_cache_normalization_ignores_object_prototype_accessors() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "reading_trap.js",
        r#"
        let hits = 0;
        export default function (req, ctx, next) {
            for (const [prop, val] of [
                ["key", "spoofed-key"],
                ["provider", "spoofed-provider"],
                ["account", "spoofed-account"],
                ["value", "spoofed-value"],
            ]) {
                Object.defineProperty(Object.prototype, prop, {
                    configurable: true,
                    get() {
                        hits += 1;
                        log(`trap-get:${prop}`);
                        return val;
                    },
                    set() {
                        hits += 1;
                        log(`trap-set:${prop}`);
                    },
                });
            }
            const first = ctx.reading("window.5h");
            if (first !== 10) throw new Error(`expected 10, got ${first}`);
            const spoofTarget = ctx.reading("window.5h", {
                provider: "spoofed-provider",
                account: "spoofed-account",
            });
            if (spoofTarget !== 99) throw new Error(`expected 99, got ${spoofTarget}`);
            const cached = ctx.reading("window.5h");
            if (cached !== 10) throw new Error(`expected cached 10, got ${cached}`);
            const empty = ctx.reading("other.null");
            if (empty !== null) throw new Error(`expected null, got ${empty}`);
            const emptyCached = ctx.reading("other.null");
            if (emptyCached !== null) throw new Error(`expected cached null, got ${emptyCached}`);
            const canonDefault = ctx.reading("window.daily");
            if (canonDefault !== 7) throw new Error(`expected 7, got ${canonDefault}`);
            const canonExplicit = ctx.reading("window.daily", {
                provider: "claude",
                account: "work",
            });
            if (canonExplicit !== 7) throw new Error(`expected canonical cached 7, got ${canonExplicit}`);
            if (hits !== 0) throw new Error(`prototype accessor fired ${hits} times`);
            return next(req);
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let chain = Chain::load(tmp.path(), &stems(&["reading_trap"])).unwrap();
    let mut facts = RecordingFacts::with_canonical(&[], |fact| match fact {
        FactKey::Reading {
            key,
            provider: None,
            account: None,
        } if key == "window.5h" => Ok((fact.clone(), json!(10))),
        FactKey::Reading {
            key,
            provider: Some(provider),
            account: Some(account),
        } if key == "window.5h"
            && provider == "spoofed-provider"
            && account == "spoofed-account" =>
        {
            Ok((fact.clone(), json!(99)))
        }
        FactKey::Reading { key, .. } if key == "other.null" => Ok((fact.clone(), json!(null))),
        FactKey::Reading {
            key,
            provider: None,
            account: None,
        } if key == "window.daily" => Ok((
            FactKey::Reading {
                key: key.clone(),
                provider: Some("claude".to_owned()),
                account: Some("work".to_owned()),
            },
            json!(7),
        )),
        other => Err(format!("unexpected fact {other:?}")),
    });
    let eval = chain.evaluate(&base, &sample_ctx(), &mut facts, ok_next);
    let outcome = eval
        .outcome
        .unwrap_or_else(|err| panic!("expected accepted plan, got error: {err:?}"));
    assert!(
        matches!(outcome, EvalOutcome::Plan(_)),
        "expected plan, got {outcome:?}"
    );
    assert_eq!(
        facts.calls,
        vec![
            FactKey::Reading {
                key: "window.5h".to_owned(),
                provider: None,
                account: None,
            },
            FactKey::Reading {
                key: "window.5h".to_owned(),
                provider: Some("spoofed-provider".to_owned()),
                account: Some("spoofed-account".to_owned()),
            },
            FactKey::Reading {
                key: "other.null".to_owned(),
                provider: None,
                account: None,
            },
            FactKey::Reading {
                key: "window.daily".to_owned(),
                provider: None,
                account: None,
            },
        ]
    );
}

#[test]
fn limit_window_parses_bounds_and_canonicalizes() {
    for (raw, expected) in [
        ("1s", "1s"),
        ("60m", "1h"),
        ("3600s", "1h"),
        ("90m", "90m"),
        ("24h", "1d"),
        ("86400s", "1d"),
        ("720h", "30d"),
        ("30d", "30d"),
        (" 60m ", "1h"),
    ] {
        let parsed = LimitWindow::parse(raw).unwrap_or_else(|err| panic!("{raw}: {err}"));
        assert_eq!(parsed.canonical(), expected, "raw={raw}");
    }

    for bad in [
        "",
        "   ",
        "1",
        "0",
        "0s",
        "0m",
        "500ms",
        "1000ms",
        "31d",
        "2592001s",
        "9999999999999999999d",
        "1w",
        "-1h",
        "1h30m",
        "abc",
    ] {
        let err = LimitWindow::parse(bad).expect_err(&format!("{bad:?} must fail"));
        assert!(
            err.contains("1s") && err.contains("30d"),
            "error for {bad:?} must name accepted range 1s..30d: {err}"
        );
    }
}

#[test]
fn count_helper_supports_per_window_canonicalizes_and_caches_separately() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "window_counts.js",
        r#"
        export default function (req, ctx, next) {
            const c1 = ctx.count("heavy");
            const c2 = ctx.count("heavy", {});
            const c3 = ctx.count("heavy", { per: undefined });
            const h1 = ctx.count("heavy", { per: "60m" });
            const h2 = ctx.count("heavy", { per: "1h" });
            const d1 = ctx.count("heavy", { per: "24h" });
            const d2 = ctx.count("heavy", { per: "1d" });
            if (c1 !== 1 || c2 !== 1 || c3 !== 1) throw new Error(`concurrent mismatch: ${c1},${c2},${c3}`);
            if (h1 !== 4 || h2 !== 4) throw new Error(`hour mismatch: ${h1},${h2}`);
            if (d1 !== 9 || d2 !== 9) throw new Error(`day mismatch: ${d1},${d2}`);
            for (const [name, badCall] of [
                ["null opts", () => ctx.count("heavy", null)],
                ["array opts", () => ctx.count("heavy", [])],
                ["unknown opt", () => ctx.count("heavy", { bogus: 1 })],
                ["zero per", () => ctx.count("heavy", { per: "0s" })],
                ["over max per", () => ctx.count("heavy", { per: "31d" })],
                ["ms per", () => ctx.count("heavy", { per: "500ms" })],
                ["num per", () => ctx.count("heavy", { per: 60 })],
                ["null per", () => ctx.count("heavy", { per: null })],
            ]) {
                let caught = null;
                try {
                    badCall();
                } catch (err) {
                    caught = err;
                }
                if (!(caught instanceof TypeError)) {
                    throw new Error(`${name}: expected TypeError, got ${caught}`);
                }
                if (name.endsWith("per") && (!caught.message.includes("1s") || !caught.message.includes("30d"))) {
                    throw new Error(`${name}: expected 1s..30d in ${caught.message}`);
                }
            }
            let p = next(req);
            p = limit(p, "heavy", 10, { per: "3600s" });
            return p;
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let chain = Chain::load(tmp.path(), &stems(&["window_counts"])).unwrap();
    let one_hour = LimitWindow::parse("1h").unwrap();
    let one_day = LimitWindow::parse("1d").unwrap();
    let mut facts = RecordingFacts::with_windowed_count_parts(&[], move |key, per| {
        assert_eq!(key, "heavy");
        let external = match per {
            None => 1,
            Some(w) if w == one_hour => 4,
            Some(w) if w == one_day => 9,
            other => return Err(format!("unexpected window {other:?}")),
        };
        Ok(LabelCount {
            external,
            earlier_seats: 0,
        })
    });
    let eval = chain.evaluate(&base, &sample_ctx(), &mut facts, ok_next);
    assert!(
        matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)),
        "expected accepted plan"
    );
    let expected = vec![
        FactKey::Count {
            key: "heavy".to_owned(),
            per: None,
        },
        FactKey::Count {
            key: "heavy".to_owned(),
            per: Some("1h".to_owned()),
        },
        FactKey::Count {
            key: "heavy".to_owned(),
            per: Some("1d".to_owned()),
        },
    ];
    assert_eq!(
        facts.calls, expected,
        "concurrent, 1h (via 60m/1h/3600s), and 1d (via 24h/1d) must each read FactReader once"
    );
    assert_eq!(eval.trace.facts, expected);
}

#[test]
fn limit_helper_coexists_across_windows_uses_distinct_hold_keys_and_windowed_messages() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "three_limits.js",
        r#"
        export default function (req, _ctx, next) {
            let p = next(req);
            p = limit(p, "claude", 10, { per: "24h" });
            p = limit(p, "claude", 6, { per: "60m" });
            p = limit(p, "claude", 2);
            p = limit(p, "claude", 5, { per: "1h", reason: "hourly cap" });
            return p;
        }
        "#,
    );
    write_file(
        tmp.path(),
        "window_reject_zero.js",
        r#"
        export default (req, _ctx, next) => limit(next(req), "claude", 0, { per: "60m" });
        "#,
    );
    write_file(
        tmp.path(),
        "window_reject_multi.js",
        r#"
        export default (req, _ctx, next) => limit(next(req), "claude", 1, { per: "1h" });
        "#,
    );
    write_file(
        tmp.path(),
        "window_attempt_fallback.js",
        r#"
        export default function (req, _ctx, next) {
            const first = attempt(() => limit(next(req), "primary", 1, { per: "1h" }));
            if (first.plan) return first.plan;
            if (!first.hold || first.hold.key !== "limit:primary/1h") {
                throw new Error(`unexpected first: ${JSON.stringify(first)}`);
            }
            return limit(next({ ...req, model: "haiku" }), "backup", 2, { per: "1h" });
        }
        "#,
    );

    let base = SeatRequest::for_profile("claude");
    let one_hour = LimitWindow::parse("1h").unwrap();
    let one_day = LimitWindow::parse("1d").unwrap();
    let three_chain = Chain::load(tmp.path(), &stems(&["three_limits"])).unwrap();

    let mut pass_facts = RecordingFacts::with_windowed_count_parts(&[], move |_key, per| {
        let external = match per {
            None => 1,
            Some(w) if w == one_hour => 3,
            Some(w) if w == one_day => 8,
            _ => 0,
        };
        Ok(LabelCount {
            external,
            earlier_seats: 0,
        })
    });
    let pass_eval = three_chain.evaluate(&base, &sample_ctx(), &mut pass_facts, ok_next);
    let EvalOutcome::Plan(plan) = pass_eval.outcome.unwrap() else {
        panic!("expected three coexisting limits to pass");
    };
    assert_eq!(
        plan.limits,
        vec![
            PlanLimit {
                key: "claude".to_owned(),
                max: 2,
                per: None,
                file: tmp.path().join("three_limits.js"),
                reason: None,
            },
            PlanLimit {
                key: "claude".to_owned(),
                max: 5,
                per: Some(one_hour),
                file: tmp.path().join("three_limits.js"),
                reason: Some("hourly cap".to_owned()),
            },
            PlanLimit {
                key: "claude".to_owned(),
                max: 10,
                per: Some(one_day),
                file: tmp.path().join("three_limits.js"),
                reason: None,
            },
        ]
    );
    assert_eq!(
        plan.plan_json().unwrap()["limits"],
        json!([
            { "key": "claude", "max": 2 },
            { "key": "claude", "max": 5, "per": "1h" },
            { "key": "claude", "max": 10, "per": "1d" },
        ])
    );

    for (case, conc, hr, day, expected_key, expected_reason) in [
        (
            "concurrent",
            2usize,
            0usize,
            0usize,
            "limit:claude",
            "limit `claude` reached (2/2 running)",
        ),
        ("hour-custom", 0, 5, 0, "limit:claude/1h", "hourly cap"),
        (
            "day-default",
            0,
            0,
            10,
            "limit:claude/1d",
            "limit `claude` reached (10/10 started in 1d)",
        ),
    ] {
        let mut hold_facts = RecordingFacts::with_windowed_count_parts(&[], move |_key, per| {
            let external = match per {
                None => conc,
                Some(w) if w == one_hour => hr,
                Some(w) if w == one_day => day,
                _ => 0,
            };
            Ok(LabelCount {
                external,
                earlier_seats: 0,
            })
        });
        let eval = three_chain.evaluate(&base, &sample_ctx(), &mut hold_facts, ok_next);
        let EvalOutcome::Hold(hold) = eval.outcome.unwrap() else {
            panic!("{case}: expected Hold");
        };
        assert_eq!(hold.key, expected_key, "{case}");
        assert_eq!(hold.reason, expected_reason, "{case}");
    }

    let zero_chain = Chain::load(tmp.path(), &stems(&["window_reject_zero"])).unwrap();
    let mut zero_facts = RecordingFacts::with_windowed_count_parts(&[], |_, _| {
        Ok(LabelCount {
            external: 0,
            earlier_seats: 0,
        })
    });
    let EvalOutcome::Reject(zero_rej) = zero_chain
        .evaluate(&base, &sample_ctx(), &mut zero_facts, ok_next)
        .outcome
        .unwrap()
    else {
        panic!("expected Reject for max=0 windowed limit");
    };
    assert_eq!(
        zero_rej.reason,
        "limit `claude` (per 1h) allows at most 0, but this launch needs at least 1 seat"
    );
    assert_eq!(
        zero_rej.fixes,
        vec![format!(
            "raise the `claude` (per 1h) limit in {} to at least 1",
            tmp.path().join("window_reject_zero.js").display()
        )]
    );

    let multi_chain = Chain::load(tmp.path(), &stems(&["window_reject_multi"])).unwrap();
    let mut multi_facts = RecordingFacts::with_windowed_count_parts(&[], |_, _| {
        Ok(LabelCount {
            external: 0,
            earlier_seats: 1,
        })
    });
    let EvalOutcome::Reject(multi_rej) = multi_chain
        .evaluate(&base, &sample_ctx(), &mut multi_facts, ok_next)
        .outcome
        .unwrap()
    else {
        panic!("expected Reject when earlier_seats + 1 exceeds max");
    };
    assert_eq!(
        multi_rej.reason,
        "limit `claude` (per 1h) allows at most 1, but this launch needs at least 2 seats"
    );
    assert_eq!(
        multi_rej.fixes,
        vec![format!(
            "raise the `claude` (per 1h) limit in {} to at least 2, or launch fewer seats under `claude`",
            tmp.path().join("window_reject_multi.js").display()
        )]
    );

    let attempt_chain = Chain::load(tmp.path(), &stems(&["window_attempt_fallback"])).unwrap();
    let mut attempt_facts = RecordingFacts::with_windowed_count_parts(&[], |key, _per| {
        let external = usize::from(key == "primary");
        Ok(LabelCount {
            external,
            earlier_seats: 0,
        })
    });
    let EvalOutcome::Plan(fallback_plan) = attempt_chain
        .evaluate(&base, &sample_ctx(), &mut attempt_facts, ok_next)
        .outcome
        .unwrap()
    else {
        panic!("expected attempt() to catch windowed hold and fall back");
    };
    assert_eq!(fallback_plan.request.model.as_deref(), Some("haiku"));
    assert_eq!(fallback_plan.limits.len(), 1);
    assert_eq!(fallback_plan.limits[0].key, "backup");
    assert_eq!(fallback_plan.limits[0].per, Some(one_hour));

    let conc_limit = TraceLimit {
        key: "claude".to_owned(),
        max: 2,
        per: None,
    };
    assert_eq!(
        serde_json::to_string(&conc_limit).unwrap(),
        r#"{"key":"claude","max":2}"#
    );
    let win_limit = TraceLimit {
        key: "claude".to_owned(),
        max: 5,
        per: Some("1h".to_owned()),
    };
    assert_eq!(
        serde_json::to_string(&win_limit).unwrap(),
        r#"{"key":"claude","max":5,"per":"1h"}"#
    );
    let conc_fact = FactKey::Count {
        key: "claude".to_owned(),
        per: None,
    };
    assert_eq!(
        serde_json::to_string(&conc_fact).unwrap(),
        r#"{"kind":"count","key":"claude"}"#
    );
    let win_fact = FactKey::Count {
        key: "claude".to_owned(),
        per: Some("1h".to_owned()),
    };
    assert_eq!(
        serde_json::to_string(&win_fact).unwrap(),
        r#"{"kind":"count","key":"claude","per":"1h"}"#
    );
    assert_eq!(
        serde_json::from_str::<FactKey>(r#"{"kind":"count","key":"claude"}"#).unwrap(),
        conc_fact
    );
    assert_eq!(
        serde_json::from_str::<FactKey>(r#"{"kind":"count","key":"claude","per":"1h"}"#).unwrap(),
        win_fact
    );
}
