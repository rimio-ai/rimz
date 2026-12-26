use super::*;

#[test]
fn min_gain_parses_supported_units() {
    for (raw, seconds) in [("30s", 30), ("20m", 1200), ("4h", 14_400), ("3d", 259_200)] {
        for text in [
            format!("min_gain = \"{raw}\""),
            format!("[codex]\nmin_gain = \"{raw}\""),
        ] {
            let config: AutoRedeemConfig = toml::from_str(&text).unwrap();
            assert_eq!(
                config.min_gain_for(config.providers.get("codex")),
                Duration::from_secs(seconds),
                "{text}"
            );
        }
    }
}

#[test]
fn a_bad_value_is_refused_in_the_table_and_in_a_subtable() {
    for (key, raw, names) in [
        ("level", "always", &["rescue", "gain", "paced"][..]),
        (
            "spend_order",
            "typo",
            &["credits_first", "resets_first"][..],
        ),
        ("min_gain", "12", &[][..]),
        ("min_gain", "1w", &[][..]),
        ("min_gain", "", &[][..]),
    ] {
        for text in [
            format!("{key} = \"{raw}\""),
            format!("[codex]\n{key} = \"{raw}\""),
        ] {
            let error = toml::from_str::<AutoRedeemConfig>(&text)
                .expect_err(&text)
                .to_string();
            for name in names {
                assert!(error.contains(name), "{text}: {error}");
            }
        }
    }
}

#[test]
fn min_gain_rejects_zero_durations() {
    for raw in ["0s", "0m", "0h", "0d"] {
        for text in [
            format!("min_gain = \"{raw}\"\n"),
            format!("[codex]\nmin_gain = \"{raw}\"\n"),
        ] {
            let err = toml::from_str::<AutoRedeemConfig>(&text)
                .expect_err("zero min_gain must fail")
                .to_string();
            assert!(err.contains("must be greater than zero"), "{text}: {err}");
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let editor = crate::config::ConfigEditor::for_home(dir.path());
    for key in [
        "harness.auto_redeem.min_gain",
        "harness.auto_redeem.codex.min_gain",
    ] {
        let err = editor
            .set(key, "0s")
            .expect_err("zero min_gain must fail via config set")
            .to_string();
        assert!(
            err.contains(key) && err.contains("must be greater than zero"),
            "{key}: {err}"
        );
    }
}
