use super::*;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use rimz::agents::{PermissionMode, Runtime, resolve_harness};
use rimz::config::MachineConfig;
use rimz::config::effective::LaunchAgents;
use rimz::config::tiers::ModelTier;
use rimz::harness::plan::LaunchFinalizeWarning;
use rimz::harness::spec::TuningSource;
use rimz::ids::AgentKind;
use rimz::launcher::placement::Placement;
use rimz::{RuntimePaths, StatePaths, WorkspaceId};

#[track_caller]
fn parse_ready(query: &str) -> LaunchDraft {
    match LaunchDraft::parse(query) {
        DraftParse::Ready(draft) => draft,
        other => panic!("expected Ready for `{query}`, got {other:?}"),
    }
}

#[track_caller]
fn parse_error(query: &str) -> String {
    match LaunchDraft::parse(query) {
        DraftParse::Error(message) => {
            assert!(
                !message.chars().any(char::is_control),
                "error for `{query}` must be one line with no raw control characters, got: {message:?}"
            );
            assert!(
                !message.contains('✗'),
                "error for `{query}` must carry no glyph, got: {message:?}"
            );
            message
        }
        other => panic!("expected Error for `{query}`, got {other:?}"),
    }
}

mod lex_and_quote {
    use super::*;

    #[test]
    fn words_are_quoted_only_where_a_shell_would_change_them() {
        let cases = [
            ("", "''"),
            ("brainstormer", "brainstormer"),
            ("tmux:%1", "tmux:%1"),
            ("a_b@c%d+e=f:g,h.i/j-k", "a_b@c%d+e=f:g,h.i/j-k"),
            ("team#feat", "team#feat"),
            ("file~1", "'file~1'"),
            ("p=~/x", "'p=~/x'"),
            ("#auth", "'#auth'"),
            ("~user", "'~user'"),
            ("=ls", "'=ls'"),
            ("a==ls", "'a==ls'"),
            ("a=b:=ls", "'a=b:=ls'"),
            ("a=b=ls", "a=b=ls"),
            ("opus[1m]", "'opus[1m]'"),
            ("a]b", "'a]b'"),
            ("hello world", "'hello world'"),
            ("café", "'café'"),
            ("it's", "'it'\\''s'"),
            ("'", "''\\'''"),
            ("line one\nline two", "$'line one\\nline two'"),
            ("a\rb", "$'a\\rb'"),
            ("a\x01b", "$'a\\x01b'"),
            ("a\x7fb", "$'a\\x7fb'"),
            ("a\\b\nc'd", "$'a\\\\b\\nc\\'d'"),
            ("--model=-x", "--model=-x"),
            ("--prompt=-x is broken", "--prompt='-x is broken'"),
            ("--prompt=p=~/x", "--prompt='p=~/x'"),
            ("--prompt==ls", "--prompt='=ls'"),
            ("--prompt=-x:=ls", "--prompt='-x:=ls'"),
            ("--prompt=-x\ny", "--prompt=$'-x\\ny'"),
            ("--prompt=a\rb", "--prompt=$'a\\rb'"),
        ];

        let actual: Vec<(&str, String)> = cases
            .iter()
            .map(|(word, _)| (*word, quote_word(word)))
            .collect();
        let expected: Vec<(&str, String)> = cases
            .iter()
            .map(|(word, quoted)| (*word, (*quoted).to_owned()))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn lexer_handles_posix_quotes_escapes_and_errors() {
        let ok_cases: &[(&str, &[&str])] = &[
            ("", &[]),
            ("   \t  ", &[]),
            (
                "brainstormer --model opus",
                &["brainstormer", "--model", "opus"],
            ),
            ("brainstormer ''", &["brainstormer", ""]),
            ("brainstormer \"\"", &["brainstormer", ""]),
            ("brainstormer $''", &["brainstormer", ""]),
            (
                "brainstormer 'a b' \"c d\"",
                &["brainstormer", "a b", "c d"],
            ),
            ("brainstormer 'it'\\''s'", &["brainstormer", "it's"]),
            (
                "brainstormer \"a\\\"b\\\\c\\$d\\`e\\xf\"",
                &["brainstormer", "a\"b\\c$d`e\\xf"],
            ),
            ("brainstormer a\\ b c\\#d", &["brainstormer", "a b", "c#d"]),
            (
                "brainstormer #note ~dir",
                &["brainstormer", "#note", "~dir"],
            ),
            (
                "brainstormer $'line one\\nline two' $'a\\\\b\\nc\\'d'",
                &["brainstormer", "line one\nline two", "a\\b\nc'd"],
            ),
            (
                "brainstormer --prompt='-x is broken'",
                &["brainstormer", "--prompt=-x is broken"],
            ),
            (
                "brainstormer --prompt=$'-x\\ny'",
                &["brainstormer", "--prompt=-x\ny"],
            ),
            (
                "brainstormer foo$bar baz$",
                &["brainstormer", "foo$bar", "baz$"],
            ),
        ];

        let actual: Vec<(&str, std::result::Result<Vec<String>, LexError>)> = ok_cases
            .iter()
            .map(|(input, _)| (*input, lex(input)))
            .collect();
        let expected: Vec<(&str, std::result::Result<Vec<String>, LexError>)> = ok_cases
            .iter()
            .map(|(input, words)| (*input, Ok(words.iter().map(|w| (*w).to_owned()).collect())))
            .collect();
        assert_eq!(actual, expected);

        let err_cases = [
            ("brainstormer 'unclosed", LexError::UnclosedQuote),
            ("brainstormer \"unclosed", LexError::UnclosedQuote),
            ("brainstormer $'unclosed", LexError::UnclosedQuote),
            ("brainstormer \"trailing\\", LexError::UnclosedQuote),
            ("brainstormer $'trailing\\", LexError::UnclosedQuote),
            ("brainstormer \\", LexError::TrailingBackslash),
        ];
        let actual_err: Vec<(&str, std::result::Result<Vec<String>, LexError>)> = err_cases
            .iter()
            .map(|(input, _)| (*input, lex(input)))
            .collect();
        let expected_err: Vec<(&str, std::result::Result<Vec<String>, LexError>)> = err_cases
            .iter()
            .map(|(input, err)| (*input, Err(err.clone())))
            .collect();
        assert_eq!(actual_err, expected_err);
    }

    #[test]
    fn lexer_decodes_ansi_c_escapes_like_bash() {
        let cases = [
            // Hex escapes: 1 to 2 hex digits, literal when no hex digit follows.
            ("$'a\\x20b'", "a b"),
            ("$'\\x7z'", "\x07z"),
            ("$'\\x01a'", "\x01a"),
            ("$'\\x7f'", "\x7f"),
            ("$'\\xG'", "\\xG"),
            // Octal escapes: 1 to 3 octal digits, masked to 8 bits.
            ("$'\\101'", "A"),
            ("$'\\1010'", "A0"),
            ("$'\\7z'", "\x07z"),
            // Unicode escapes: 1 to 4 (`\u`) and 1 to 8 (`\U`) hex digits.
            ("$'\\u00e9'", "é"),
            ("$'\\ue9'", "é"),
            ("$'\\u00e9a'", "éa"),
            ("$'\\uG'", "\\uG"),
            ("$'\\U0001f600'", "😀"),
            ("$'\\U000000410'", "A0"),
            // Control escapes (`\cX`).
            ("$'\\cA'", "\x01"),
            ("$'\\ca'", "\x01"),
            ("$'\\c['", "\x1b"),
            ("$'\\c?'", "\x7f"),
            ("$'\\c\\\\'", "\x1c"),
            ("$'\\c\\\\x'", "\x1cx"),
            ("$'a\\c'", "a\\c"),
            ("$'\\uD800'", "\u{FFFD}"),
            ("$'\\U00110000'", "\u{FFFD}"),
        ];

        let actual: Vec<(&str, std::result::Result<Vec<String>, LexError>)> = cases
            .iter()
            .map(|(input, _)| (*input, lex(input)))
            .collect();
        let expected: Vec<(&str, std::result::Result<Vec<String>, LexError>)> = cases
            .iter()
            .map(|(input, word)| (*input, Ok(vec![(*word).to_owned()])))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn lexer_rejects_interior_nul_and_keeps_unclosed_escape_pending() {
        let rejected = [
            "a\0b",
            "'a\0b'",
            "\"a\0b\"",
            "$'a\0b'",
            "a\\\0b",
            "'a\0",
            "\"a\0",
            "$'a\0",
            "$'a\\x00b'",
            "$'\\x0'",
            "$'\\0'",
            "$'\\00'",
            "$'\\000'",
            "$'\\400'",
            "$'\\u0'",
            "$'\\u0000'",
            "$'\\U00000000'",
            "$'\\c@'",
            "$'\\c`'",
            "$'a\\x00b' 'unclosed",
            "$'a\\x00b' \\",
        ];
        for input in rejected {
            assert_eq!(
                lex(input),
                Err(LexError::InteriorNul),
                "expected InteriorNul for {input:?}"
            );
            let parsed = LaunchDraft::parse(&format!("brainstormer --prompt {input}"));
            assert!(
                matches!(parsed, DraftParse::Error(_)),
                "expected DraftParse::Error for {input:?}, got {parsed:?}"
            );
        }

        let still_typing = [
            "$'\\x0",
            "$'a\\x0",
            "$'\\0",
            "$'\\00",
            "$'\\u0",
            "$'\\u00",
            "$'\\U0000",
        ];
        for input in still_typing {
            assert_eq!(
                lex(input),
                Err(LexError::UnclosedQuote),
                "expected UnclosedQuote while typing {input:?}"
            );
            assert_eq!(
                LaunchDraft::parse(&format!("brainstormer --prompt {input}")),
                DraftParse::Pending(Pending::Quote),
                "expected Pending::Quote while typing {input:?}"
            );
        }

        let with_nul = "brainstormer --prompt $'a\\x00b'";
        assert_eq!(
            set_flag(with_nul, Slot::Model, Some("neon")),
            "brainstormer --prompt $'a\\x00b' --model neon"
        );
        assert_eq!(set_flag(with_nul, Slot::Prompt, None), "brainstormer");
        assert_eq!(
            set_flag("brainstormer --prompt 'a\0", Slot::Model, Some("neon")),
            "brainstormer --model neon --prompt 'a\0"
        );
    }

    proptest! {
        #[test]
        fn lex_of_quote_word_round_trips_arbitrary_strings(word in any::<String>()) {
            let quoted = quote_word(&word);
            let lexed = lex(&quoted);
            if word.contains('\0') {
                prop_assert_eq!(lexed, Err(LexError::InteriorNul), "quoted={:?}", quoted);
            } else {
                prop_assert_eq!(lexed, Ok(vec![word.clone()]), "quoted={:?}", quoted);
            }
        }

        #[test]
        fn lex_of_quote_word_round_trips_adversarial_shell_strings(
            word in proptest::string::string_regex("[\\x00-\\x1f\\x7fa-zA-Z0-9 _'\"\\\\$#~\\[\\]\\-=:./é]{0,40}")
                .unwrap()
        ) {
            let quoted = quote_word(&word);
            let lexed = lex(&quoted);
            if word.contains('\0') {
                prop_assert_eq!(lexed, Err(LexError::InteriorNul), "quoted={:?}", quoted);
            } else {
                prop_assert_eq!(lexed, Ok(vec![word.clone()]), "quoted={:?}", quoted);
            }
        }
    }
}

mod parse {
    use super::*;

    #[test]
    fn parse_pending_states_cover_open_quotes_and_trailing_value_flags() {
        let cases = [
            ("brainstormer --prompt 'hello", Pending::Quote),
            ("brainstormer --prompt \"hello", Pending::Quote),
            ("brainstormer --prompt $'hello", Pending::Quote),
            ("brainstormer --model", Pending::Value("--model".to_owned())),
            (
                "brainstormer --model ",
                Pending::Value("--model".to_owned()),
            ),
            ("brainstormer -n", Pending::Value("-n".to_owned())),
            ("brainstormer --name", Pending::Value("--name".to_owned())),
            (
                "brainstormer --prompt",
                Pending::Value("--prompt".to_owned()),
            ),
            ("brainstormer --tier", Pending::Value("--tier".to_owned())),
            // A flag with a closed value list is pending too, not an invalid empty value.
            (
                "brainstormer --input-format",
                Pending::Value("--input-format".to_owned()),
            ),
            (
                "brainstormer --harness",
                Pending::Value("--harness".to_owned()),
            ),
            (
                "brainstormer --budget",
                Pending::Value("--budget".to_owned()),
            ),
            (
                "brainstormer --prompt -- --model",
                Pending::Value("--model".to_owned()),
            ),
            (
                "brainstormer --report=",
                Pending::Value("--report=".to_owned()),
            ),
            ("--model", Pending::Value("--model".to_owned())),
            // Strict flag prefixes in flag position (`-` and `--` included).
            ("brain --mod", Pending::Flag("--mod".to_owned())),
            ("brain -", Pending::Flag("-".to_owned())),
            ("brain --n", Pending::Flag("--n".to_owned())),
            ("brain --", Pending::Flag("--".to_owned())),
            ("brain --m", Pending::Flag("--m".to_owned())),
            ("--mod", Pending::Flag("--mod".to_owned())),
            ("-", Pending::Flag("-".to_owned())),
            ("--", Pending::Flag("--".to_owned())),
            ("brain --prompt 'hi' -", Pending::Flag("-".to_owned())),
            ("brain 'fix' -", Pending::Flag("-".to_owned())),
            ("brain --from-trunk --", Pending::Flag("--".to_owned())),
            ("brain --prompt -- --mod", Pending::Flag("--mod".to_owned())),
            ("brain --prompt -- --", Pending::Flag("--".to_owned())),
            (
                "brain --prompt --mod --mod",
                Pending::Flag("--mod".to_owned()),
            ),
            ("brain -w --mod", Pending::Flag("--mod".to_owned())),
            ("brain --report -", Pending::Flag("-".to_owned())),
            ("brain '-' -", Pending::Flag("-".to_owned())),
            ("brain '-' --mod", Pending::Flag("--mod".to_owned())),
            (
                "rimz agents launch brain --mod",
                Pending::Flag("--mod".to_owned()),
            ),
        ];

        let actual: Vec<(&str, DraftParse)> = cases
            .iter()
            .map(|(query, _)| (*query, LaunchDraft::parse(query)))
            .collect();
        let expected: Vec<(&str, DraftParse)> = cases
            .iter()
            .map(|(query, pending)| (*query, DraftParse::Pending(pending.clone())))
            .collect();
        assert_eq!(actual, expected);

        // Complete flags and hyphen tokens in value or passthrough positions parse Ready, not
        // Pending::Flag.
        let ready_cases: &[(&str, &[&str])] = &[
            ("brain --fast", &["agents", "launch", "brain", "--fast"]),
            (
                "brain --prompt -",
                &["agents", "launch", "brain", "--prompt=-"],
            ),
            (
                "brain --prompt --",
                &["agents", "launch", "brain", "--prompt=--"],
            ),
            (
                "brain --prompt --mod",
                &["agents", "launch", "brain", "--prompt=--mod"],
            ),
            (
                "brain --model -",
                &["agents", "launch", "brain", "--model=-"],
            ),
            ("brain -w -", &["agents", "launch", "brain", "--worktree=-"]),
            ("brain -- -", &["agents", "launch", "brain", "--", "-"]),
            (
                "brain --prompt - --bg",
                &["agents", "launch", "brain", "--bg", "--prompt=-"],
            ),
            (
                "brain -w - --bg",
                &["agents", "launch", "brain", "--worktree=-", "--bg"],
            ),
            (
                "brain -- - --bg",
                &["agents", "launch", "brain", "--", "-", "--bg"],
            ),
            (
                "brain '-' --bg",
                &["agents", "launch", "brain", "--bg", "--prompt=-"],
            ),
            (
                "brain \"-\" --bg",
                &["agents", "launch", "brain", "--bg", "--prompt=-"],
            ),
            (
                "brain $'-' --bg",
                &["agents", "launch", "brain", "--bg", "--prompt=-"],
            ),
            (
                "brain \\- --bg",
                &["agents", "launch", "brain", "--bg", "--prompt=-"],
            ),
            ("brain '-'", &["agents", "launch", "brain", "--prompt=-"]),
            (
                "brain --bg '-'",
                &["agents", "launch", "brain", "--bg", "--prompt=-"],
            ),
            ("'-' --bg", &["agents", "launch", "-", "--bg"]),
            ("brain -- --", &["agents", "launch", "brain", "--", "--"]),
            (
                "brain -- --mod",
                &["agents", "launch", "brain", "--", "--mod"],
            ),
        ];
        let ready_actual: Vec<(&str, std::result::Result<Vec<String>, String>)> = ready_cases
            .iter()
            .map(|(query, _)| {
                let outcome = match LaunchDraft::parse(query) {
                    DraftParse::Ready(draft) => Ok(draft.argv()),
                    other => Err(format!("{other:?}")),
                };
                (*query, outcome)
            })
            .collect();
        let ready_expected: Vec<(&str, std::result::Result<Vec<String>, String>)> = ready_cases
            .iter()
            .map(|(query, argv)| (*query, Ok(argv.iter().map(|s| (*s).to_owned()).collect())))
            .collect();
        assert_eq!(ready_actual, ready_expected);

        // A complete flag that is also a prefix of a longer flag is not a strict prefix.
        let overlapping = clap::Command::new("launch")
            .arg(
                clap::Arg::new("fast")
                    .long("fast")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                clap::Arg::new("fast_mode")
                    .long("fast-mode")
                    .action(ArgAction::SetTrue),
            );
        assert!(!is_strict_flag_prefix(&overlapping, "--fast"));
        assert!(is_strict_flag_prefix(&overlapping, "--fas"));
        assert!(is_strict_flag_prefix(&overlapping, "--fast-"));
    }

    #[test]
    fn parse_errors_are_one_line_and_name_the_flag() {
        let exact_cases = [
            (
                "brainstormer --modle opus",
                "--modle is not a launch flag: did you mean --model?",
            ),
            ("brain - --bg", "- is not a launch flag"),
            ("brain - fix", "- is not a launch flag"),
            ("- --bg", "- is not a launch flag"),
            ("brain - --mod", "- is not a launch flag"),
            ("brain - --model", "- is not a launch flag"),
            ("brain --report - --bg", "- is not a launch flag"),
            (
                "brain --mod neon",
                "--mod is not a launch flag: did you mean --model?",
            ),
            (
                "brain --model --mod",
                "--mod is not a launch flag: did you mean --model?",
            ),
            (
                "brain --mod opus --mod",
                "--mod is not a launch flag: did you mean --model?",
            ),
            (
                "brain --modle opus --mod",
                "--modle is not a launch flag: did you mean --model?",
            ),
            (
                "brain --ask --yolo -",
                "--ask and --yolo conflict: keep one",
            ),
            (
                "brain --ask --yolo --",
                "--ask and --yolo conflict: keep one",
            ),
            (
                "brain --he",
                "--he is not a launch flag: did you mean --help?",
            ),
            (
                "brain --from-p",
                "--from-p is not a launch flag: did you mean --from-pr?",
            ),
            ("brain --mod \\", "trailing backslash"),
            (
                "brainstormer --frobnicate",
                "--frobnicate is not a launch flag",
            ),
            (
                "brainstormer '--model[1]'",
                "--model[1] is not a launch flag: did you mean --model?",
            ),
            (
                "brainstormer $'--bad\\nflag'",
                "--bad\\nflag is not a launch flag",
            ),
            (
                "brainstormer --model opus --tier senior",
                "--model and --tier conflict: keep one",
            ),
            (
                "brainstormer --ask --yolo",
                "--ask and --yolo conflict: keep one",
            ),
            (
                "brainstormer --fast --no-fast",
                "--fast and --no-fast conflict: keep one",
            ),
            ("brainstormer --model --yolo", "--model needs a value"),
            ("brainstormer --model --", "--model needs a value"),
            ("brainstormer --model --model=opus", "--model needs a value"),
            ("brainstormer -n --name", "--name needs a value"),
            ("brainstormer --model -- --model", "--model needs a value"),
            (
                "brainstormer --input-format --yolo",
                "--input-format needs a value",
            ),
            // An invalid value names the flag, the value, and clap's possible values.
            (
                "brainstormer --report=bogus",
                "--report: 'bogus' is not one of true, false",
            ),
            (
                "brainstormer --report=$'bad\\nvalue'",
                "--report: 'bad\\nvalue' is not one of true, false",
            ),
            // A value parser's refusal names the flag, the value, and the parser's reason.
            (
                "brainstormer --tier bogus",
                "--tier: 'bogus': unknown tier key \"bogus\"; did you mean \"intern\"? Valid keys: intern, junior, senior, principal",
            ),
            (
                "brainstormer --tier $'a\\nb'",
                "--tier: 'a\\nb': unknown tier key \"a\\nb\"; did you mean \"intern\"? Valid keys: intern, junior, senior, principal",
            ),
            (
                "brainstormer --isolation bogus",
                "--isolation: 'bogus': isolation must be `host`, `scoped`, or `sandbox`",
            ),
            (
                "brainstormer --budget nope",
                "--budget: 'nope': invalid budget `nope`; use a non-negative dollar amount such as `5`, `$4.50`, or `20/day`",
            ),
            (
                "brainstormer --stay nope",
                "--stay: 'nope': expected `true`, `false`, or a rest such as `10m`: unknown duration unit `nope`; use s/m/h/d",
            ),
            (
                "brainstormer --timeout nope",
                "--timeout: 'nope': unknown duration unit `nope`; use s/m/h/d",
            ),
            // Clap's own sentence stands where "is not a launch flag" or "conflict" would
            // misdescribe the error: retired flags, a repeated flag, a missing requirement.
            (
                "brainstormer --from-pr=42",
                "unexpected argument '--from-pr [<PR>]' found; check the pull request out with `rimz worktree new --from-pr <PR>`, then launch into its tree with `-w NAME`",
            ),
            (
                "brainstormer --fresh",
                "unexpected argument '--fresh [<FRESH>]' found; use --existing to launch new sessions into an existing worktree that holds work",
            ),
            (
                "brainstormer --detach",
                "unexpected argument '--detach [<DETACH>]' found; launches send no report by default: drop --detach, or pass `--report=false` on `--stay false`",
            ),
            (
                "brainstormer --agent claude",
                "`--agent` was replaced by `--harness` with `--model` (a fresh harness needs a model)",
            ),
            (
                "brainstormer --model opus --model sonnet",
                "the argument '--model <MODEL>' cannot be used multiple times",
            ),
            (
                "",
                "the following required arguments were not provided: <SPEC>",
            ),
            (
                "rimz agents launch",
                "the following required arguments were not provided: <SPEC>",
            ),
            (
                "brainstormer --from-trunk",
                "the following required arguments were not provided: --worktree [<NAME>]",
            ),
            ("brainstormer --help", "--help is not a launch flag"),
            ("brainstormer -h", "-h is not a launch flag"),
            ("brainstormer \\", "trailing backslash"),
            // Extra bare positional after the spec and prompt maps to the quoting hint.
            (
                "brain fix the footer",
                "quote a prompt of several words, or press ⇧⇥",
            ),
            (
                "brain --model opus fix the footer",
                "quote a prompt of several words, or press ⇧⇥",
            ),
            (
                "brain 'fix auth' extra",
                "quote a prompt of several words, or press ⇧⇥",
            ),
            (
                "brain fix the --mod",
                "quote a prompt of several words, or press ⇧⇥",
            ),
        ];

        let actual: Vec<(&str, String)> = exact_cases
            .iter()
            .map(|(query, _)| (*query, parse_error(query)))
            .collect();
        let expected: Vec<(&str, String)> = exact_cases
            .iter()
            .map(|(query, msg)| (*query, (*msg).to_owned()))
            .collect();
        assert_eq!(actual, expected);

        // The harness list grows with each adapter, so its message is pinned up to the list.
        let harness = parse_error("brainstormer --harness bogus");
        assert!(
            harness.starts_with(
                "--harness: 'bogus': unknown harness `bogus`; valid harnesses: claude, "
            ),
            "unexpected --harness refusal: {harness:?}"
        );
    }

    #[test]
    fn parse_refuses_flags_the_popup_cannot_run() {
        let cases = [
            (
                "brainstormer -p hi",
                "-p starts a supervised run; run it in a shell",
            ),
            (
                "brainstormer --print hi",
                "-p starts a supervised run; run it in a shell",
            ),
            (
                "brainstormer --stay false hi",
                "--stay false starts a supervised run; run it in a shell",
            ),
            (
                "brainstormer --stdin",
                "--stdin cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --input-format text",
                "--input-format cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --input-format stream-json",
                "--input-format cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --resume",
                "--resume cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --resume sess-1",
                "--resume cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --continue",
                "--continue cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --keep",
                "--keep cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --max-turns 5",
                "--max-turns cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --root /other",
                "--root cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --tmux --zellij",
                "--zellij cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --tmux",
                "--tmux cannot run from the palette; run it in a shell",
            ),
            (
                "brainstormer --color always",
                "--color cannot run from the palette; run it in a shell",
            ),
            (
                "--mux tmux brainstormer",
                "--mux cannot run from the palette; run it in a shell",
            ),
        ];

        let actual: Vec<(&str, String)> = cases
            .iter()
            .map(|(query, _)| (*query, parse_error(query)))
            .collect();
        let expected: Vec<(&str, String)> = cases
            .iter()
            .map(|(query, msg)| (*query, (*msg).to_owned()))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn parse_accepts_optional_prefix_and_prompt_equivalences() {
        let bare = parse_ready("brainstormer --model opus 'fix auth'");
        let shorthand = parse_ready("rimz agents brainstormer --model opus --prompt 'fix auth'");
        let full = parse_ready("rimz agents launch brainstormer --model opus --prompt 'fix auth'");
        assert_eq!(bare, shorthand);
        assert_eq!(shorthand, full);

        // Subcommand-shaped specs and `#`/`@` specs sidestep shorthand routing.
        for spec in ["list", "show", "launch", "#auth", "@coder"] {
            let draft = parse_ready(spec);
            assert_eq!(draft.argv(), vec!["agents", "launch", spec]);
        }

        // A prefixed command line has no selected row, so clap reads its first positional as the
        // spec.
        let draft = parse_ready("rimz agents launch --model opus fix");
        let slots = draft.slots();
        assert_eq!(slots.spec, "fix");
        assert_eq!(slots.prompt, None);
    }
}

mod render {
    use super::*;

    #[test]
    fn canonical_rendering_order_quoting_and_round_trip() {
        let cases: &[(&str, &str)] = &[
            ("brainstormer", "rimz agents launch brainstormer"),
            // A full scrambled flag set renders in the canonical order.
            (
                "brainstormer 'fix auth' --bg --new-tab -n lead --from-trunk -w palette-m \
             --yolo --fast --effort high --harness claude --model opus \
             --description 'check #1' --budget 5.123 -- --verbose 'two words'",
                "rimz agents launch brainstormer --model opus --harness claude --effort high \
             --fast --yolo -w palette-m --from-trunk -n lead --new-tab --bg \
             --description 'check #1' --budget 5.123 --prompt 'fix auth' -- --verbose 'two words'",
            ),
            // Alternative mutually exclusive variants in their slots.
            (
                "brainstormer --bg --new-pane --cwd '/tmp/my dir' --ask --no-fast --tier senior",
                "rimz agents launch brainstormer --tier senior --no-fast --ask --cwd '/tmp/my dir' --new-pane --bg",
            ),
            (
                "brainstormer --auto-approve -w --from-trunk",
                "rimz agents launch brainstormer --auto-approve -w --from-trunk",
            ),
            // Bare -w never renders -w ''.
            ("brainstormer -w", "rimz agents launch brainstormer -w"),
            (
                "brainstormer --worktree feat --name lead",
                "rimz agents launch brainstormer -w feat -n lead",
            ),
            // Explicit empty strings stay explicit.
            (
                "brainstormer --model ''",
                "rimz agents launch brainstormer --model ''",
            ),
            (
                "brainstormer --effort ''",
                "rimz agents launch brainstormer --effort ''",
            ),
            (
                "brainstormer --prompt ''",
                "rimz agents launch brainstormer --prompt ''",
            ),
            // Hyphen-leading values use `=` form so they round-trip.
            (
                "brainstormer --prompt '-x is broken'",
                "rimz agents launch brainstormer --prompt='-x is broken'",
            ),
            (
                "brainstormer --model=-x --effort=-y",
                "rimz agents launch brainstormer --model=-x --effort=-y",
            ),
            (
                "brainstormer --description='-a b'",
                "rimz agents launch brainstormer --description='-a b'",
            ),
            // Quoting edge cases: brackets, leading #, leading ~, multiline $'...'.
            (
                "brainstormer --model 'opus[1m]' --prompt '#auth'",
                "rimz agents launch brainstormer --model 'opus[1m]' --prompt '#auth'",
            ),
            (
                "brainstormer --prompt '~home'",
                "rimz agents launch brainstormer --prompt '~home'",
            ),
            (
                "brainstormer --prompt $'line one\\nline two'",
                "rimz agents launch brainstormer --prompt $'line one\\nline two'",
            ),
            (
                "brainstormer --prompt $'a\\\\b\\nc\\'d'",
                "rimz agents launch brainstormer --prompt $'a\\\\b\\nc\\'d'",
            ),
            // Unmodelled flags keep typed order and raw values (no lossy BudgetSpec re-spelling);
            // modelled `--existing` renders in its fixed slot before extras.
            (
                "brainstormer --budget 5.123 --account work --existing",
                "rimz agents launch brainstormer --existing --budget 5.123 --account work",
            ),
            (
                "brainstormer --existing --account work --budget 5.123",
                "rimz agents launch brainstormer --existing --account work --budget 5.123",
            ),
            // Interleaved repeated --append-system-prompt-file keeps exact typed order.
            (
                "brainstormer --append-system-prompt-file a.md --budget 5.123 --append-system-prompt-file b.md",
                "rimz agents launch brainstormer --append-system-prompt-file a.md --budget 5.123 --append-system-prompt-file b.md",
            ),
            // Unmodelled stay/timeout/report/isolation/channel/subagent-profile/schema.
            (
                "brainstormer --stay true --timeout 10m --isolation scoped --channel docs --subagent-profile",
                "rimz agents launch brainstormer --stay true --timeout 10m --isolation scoped --channel docs --subagent-profile",
            ),
            (
                "brainstormer --stay 15m --report=false --schema string",
                "rimz agents launch brainstormer --stay 15m --report=false --schema string",
            ),
            // Harness alias canonicalizes to runtime name.
            (
                "brainstormer --harness agy --model neon",
                "rimz agents launch brainstormer --model neon --harness antigravity",
            ),
        ];

        let actual: Vec<(&str, String)> = cases
            .iter()
            .map(|(query, _)| (*query, parse_ready(query).command_line()))
            .collect();
        let expected: Vec<(&str, String)> = cases
            .iter()
            .map(|(query, rendered)| (*query, (*rendered).to_owned()))
            .collect();
        assert_eq!(actual, expected);

        // Round-trip & idempotence for every case, plus hyphen-leading -w / -n and bare --report.
        for query in cases.iter().map(|(q, _)| *q).chain([
            "brainstormer --worktree=-x",
            "brainstormer --name=-x",
            "brainstormer --report",
            "brainstormer -- -- -v",
        ]) {
            let draft = parse_ready(query);
            let rendered = draft.command_line();
            let reparsed = LaunchDraft::parse(&rendered);
            assert_eq!(
                reparsed,
                DraftParse::Ready(draft),
                "round-trip mismatch for `{query}` via `{rendered}`"
            );
            let DraftParse::Ready(reparsed_draft) = reparsed else {
                unreachable!();
            };
            assert_eq!(
                reparsed_draft.command_line(),
                rendered,
                "rendering not idempotent for `{query}`"
            );
        }
    }

    fn eval_command_line_in_shell(
        shell: &Path,
        shell_args: &[&str],
        prelude: &str,
        command_line: &str,
        cwd: &Path,
    ) -> Vec<String> {
        let script = format!("{prelude}rimz() {{ printf -- '%s\\0' \"$@\"; }}\n{command_line}\n");
        let output = std::process::Command::new(shell)
            .args(shell_args)
            .arg(&script)
            .current_dir(cwd)
            .output()
            .unwrap_or_else(|err| panic!("failed to run {}: {err}", shell.display()));
        assert!(
            output.status.success(),
            "shell {} exited {:?} on `{command_line}`\nstdout: {:?}\nstderr: {:?}",
            shell.display(),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(
            output.stdout.ends_with(b"\0"),
            "shell {} produced non-NUL-terminated stdout for `{command_line}`: {:?}",
            shell.display(),
            output.stdout,
        );
        output.stdout[..output.stdout.len() - 1]
            .split(|&byte| byte == b'\0')
            .map(|arg| {
                String::from_utf8(arg.to_vec()).unwrap_or_else(|err| {
                    panic!(
                        "shell {} emitted non-UTF-8 arg for `{command_line}`: {err}",
                        shell.display()
                    )
                })
            })
            .collect()
    }

    #[test]
    #[expect(
        clippy::print_stderr,
        reason = "report skipped zsh leg on hosts without zsh on PATH"
    )]
    fn command_line_round_trips_through_real_bash_and_zsh() {
        // Seed files matching bracket globs so an unquoted `opus[1m]` or `-opus[1m]` would expand.
        let dir = tempfile::tempdir().unwrap();
        for trap in ["opus1", "-opus1"] {
            std::fs::write(dir.path().join(trap), "").unwrap();
        }

        let queries: &[&str] = &[
            // Model position: brackets, spaces, apostrophes, control chars, leading hyphens.
            "brainstormer --model 'opus[1m]'",
            "brainstormer --model \"my 'model' name\"",
            "brainstormer --model $'opus\\x01a\\nline\\t\\x7f'",
            "brainstormer --model=-value",
            "brainstormer --model='-opus[1m]'",
            "brainstormer --model=-x:=ls",
            // Name position: brackets, spaces, apostrophes, control chars, leading hyphens.
            "brainstormer -n 'opus[1m]'",
            "brainstormer -n \"it's lead\"",
            "brainstormer -n $'a\\tb\\rc\\x01d'",
            "brainstormer --name=-lead",
            "brainstormer --name=\"-lead '1'\"",
            // Prompt position: brackets, spaces, apostrophes, control chars, leading hyphens,
            // `MAGIC_EQUAL_SUBST` forms (`=ls`, `~/x`, `:=ls`), and leading `#`.
            "brainstormer --prompt 'opus[1m]'",
            "brainstormer --prompt \"it's a 'multi word' prompt\"",
            "brainstormer --prompt $'line one\\nline two\\r\\t\\x01a\\x7f'",
            "brainstormer --prompt=-value",
            "brainstormer --prompt='-x is broken'",
            "brainstormer --prompt=-x:=ls",
            "brainstormer --prompt==ls",
            "brainstormer --prompt=~/x",
            "brainstormer --prompt=$'-x\\ny'",
            "brainstormer --prompt '#auth'",
            "brainstormer --prompt 'a=b:=ls'",
            // Passthrough position: all value classes together.
            "brainstormer -- 'opus[1m]' 'two words' \"it's\" $'a\\nb\\x01\\x7f' -value --flag=-value --flag=-x:=ls '=ls' 'a=b:=ls' '#note' '~/x'",
        ];

        let rendered: Vec<(&str, String, Vec<String>)> = queries
            .iter()
            .map(|&query| {
                let draft = parse_ready(query);
                (query, draft.command_line(), draft.argv())
            })
            .collect();

        let bash = which::which("bash").expect("bash must be on PATH");
        let bash_actual: Vec<(&str, String, Vec<String>)> = rendered
            .iter()
            .map(|(query, line, _)| {
                (
                    *query,
                    line.clone(),
                    eval_command_line_in_shell(
                        &bash,
                        &["--norc", "--noprofile", "-c"],
                        "",
                        line,
                        dir.path(),
                    ),
                )
            })
            .collect();
        assert_eq!(bash_actual, rendered, "bash round-trip mismatch");

        let Ok(zsh) = which::which("zsh") else {
            eprintln!("skipping zsh round-trip leg: `zsh` is not on PATH");
            return;
        };
        let zsh_actual: Vec<(&str, String, Vec<String>)> = rendered
            .iter()
            .map(|(query, line, _)| {
                (
                    *query,
                    line.clone(),
                    eval_command_line_in_shell(
                        &zsh,
                        &["-f", "-c"],
                        "setopt MAGIC_EQUAL_SUBST\n",
                        line,
                        dir.path(),
                    ),
                )
            })
            .collect();
        assert_eq!(
            zsh_actual, rendered,
            "zsh MAGIC_EQUAL_SUBST round-trip mismatch"
        );
    }
}

mod preview {
    use super::*;

    pub(super) struct PreviewFixture {
        pub(super) root: tempfile::TempDir,
        pub(super) project: PathBuf,
        pub(super) machine: MachineConfig,
        pub(super) effective: LaunchAgents,
        pub(super) runtime: RuntimePaths,
        pub(super) state: StatePaths,
    }

    impl PreviewFixture {
        pub(super) fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("project");
            std::fs::create_dir_all(project.join(".rimz")).unwrap();
            std::fs::create_dir(root.path().join("agents")).unwrap();
            std::fs::create_dir(root.path().join("teams")).unwrap();
            for (rel, content) in [
                (
                    "agents/claude.md",
                    "---\ndescription: Claude base\ntools: [Read]\neffort: medium\n---\nClaude house.",
                ),
                (
                    "agents/codex.md",
                    "---\ndescription: Codex base\ntools: [Read]\neffort: low\n---\nCodex house.",
                ),
                (
                    "agents/lead.md",
                    "---\ndescription: Lead\nharness: claude\nmodel: opus\neffort: high\ntools: [Read]\n---\nLead craft.",
                ),
                (
                    "agents/worker.md",
                    "---\ndescription: Worker\nharness: codex\nmodel: astra\ntools: [Read]\n---\nWorker craft.",
                ),
                (
                    "teams/duo.md",
                    "---\ndescription: Two-seat team\nleader: alpha\nstages: [Work]\nroles:\n  - profile: lead\n    role: alpha\n    owns: [Work]\n  - profile: worker\n    role: beta\n---\nTeam.\n",
                ),
            ] {
                std::fs::write(root.path().join(rel), content).unwrap();
            }
            let config_toml = "[tiers]\nintern = ['luna', 'haiku']\njunior = ['sol', 'sonnet']\n\
             senior = ['opus', 'astra']\nprincipal = ['fable']\n";
            std::fs::write(root.path().join("config.toml"), config_toml).unwrap();

            let machine = MachineConfig::parse_text(
                &root.path().join("config.toml"),
                config_toml,
                root.path(),
            )
            .unwrap();
            let effective =
                rimz::config::effective::load_with_roots(&machine, &project, root.path()).unwrap();
            let id = WorkspaceId::from_project_root(&project);
            let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
            let state = StatePaths::under(id, root.path()).unwrap();
            runtime.ensure_dirs().unwrap();
            Self {
                root,
                project,
                machine,
                effective,
                runtime,
                state,
            }
        }

        pub(super) fn context(&self, with_room: bool) -> PreviewContext<'_> {
            PreviewContext {
                snapshot: None,
                machine: &self.machine,
                effective: &self.effective,
                room: with_room.then_some((&self.runtime, &self.state)),
                lane: None,
                cwd: &self.project,
                repo_root: None,
                now: preview_now(),
            }
        }

        pub(super) fn exhaust_claude_opus(&self) {
            let reset = preview_now() + jiff::SignedDuration::from_hours(1);
            rimz::disk::atomic::write_temp_then_rename_cache(
                &rimz::agents::account::RateLimitsCache::shared_path(&self.runtime),
                &rimz::agents::account::RateLimitsCache {
                    entries: [(
                        rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
                        rimz::agents::account::RateLimitCacheEntry {
                            limits: rimz::agents::AgentRateLimits {
                                windows: vec![rimz::agents::RateLimitWindow {
                                    scope: Some(rimz::agents::RateLimitWindowScope {
                                        id: "model:opus".to_owned(),
                                        label: "opus".to_owned(),
                                    }),
                                    used_percentage: Some(100),
                                    duration_mins: Some(300),
                                    resets_at: Some(reset),
                                    ..Default::default()
                                }],
                            },
                            ..Default::default()
                        },
                    )]
                    .into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }

    #[test]
    fn preview_plain_profile_model_override_effort_source_tier_move_and_multicell_refusal() {
        let fixture = PreviewFixture::new();

        // 1. Plain profile: resolves provider, model, effort, and profile tuning source.
        let plain = parse_ready("lead")
            .preview(&fixture.context(false))
            .expect("plain profile preview");
        assert_eq!(plain.provider.as_str(), "claude");
        assert_eq!(plain.model.as_deref(), Some("opus"));
        assert_eq!(plain.tier, None);
        assert_eq!(plain.effort.as_deref(), Some("high"));
        assert_eq!(
            plain.effort_source,
            Some(TuningSource::Profile("lead".to_owned()))
        );
        assert!(
            plain.warnings.is_empty(),
            "unexpected warnings: {:?}",
            plain.warnings
        );

        // 2. `--model` moves provider from claude to codex.
        let moved = parse_ready("lead --model astra")
            .preview(&fixture.context(false))
            .expect("model override preview");
        assert_eq!(moved.provider.as_str(), "codex");
        assert_eq!(moved.model.as_deref(), Some("astra"));
        assert_eq!(moved.tier, None);
        assert_eq!(moved.effort.as_deref(), Some("high"));
        assert_eq!(
            moved.effort_source,
            Some(TuningSource::Profile("lead".to_owned()))
        );

        // 3. `--effort` from flag vs from profile changes TuningSource.
        let flagged_effort = parse_ready("lead --effort low")
            .preview(&fixture.context(false))
            .expect("effort flag preview");
        assert_eq!(flagged_effort.effort.as_deref(), Some("low"));
        assert_eq!(
            flagged_effort.effort_source,
            Some(TuningSource::Flag("--effort"))
        );

        // 4. `--tier` routing with an exhausted first choice emits TierMoved warning and stamp.
        fixture.exhaust_claude_opus();
        let tiered = parse_ready("lead --tier senior")
            .preview(&fixture.context(true))
            .expect("tier routing preview");
        assert_eq!(tiered.provider.as_str(), "codex");
        assert_eq!(tiered.model.as_deref(), Some("astra"));
        let stamp = tiered.tier.as_ref().expect("tier stamp");
        assert_eq!(stamp.tier, rimz::config::tiers::ModelTier::Senior);
        assert_eq!(stamp.model, "astra");
        assert!(
            stamp.moved(),
            "expected tier stamp to record skip: {stamp:?}"
        );
        assert!(
            tiered.warnings.iter().any(|warning| {
                matches!(
                    warning,
                    PreviewWarning::Finalize(LaunchFinalizeWarning::TierMoved { .. })
                )
            }),
            "expected TierMoved warning, got: {:?}",
            tiered.warnings
        );

        // 5. Multi-cell team spec and inline multi-cell spec are refused; one team role resolves.
        let role_preview = parse_ready("duo.alpha")
            .preview(&fixture.context(false))
            .expect("single team role preview");
        assert_eq!(role_preview.provider.as_str(), "claude");
        assert_eq!(role_preview.model.as_deref(), Some("opus"));

        // A refusal the launch would raise is the preview's refusal: a prompt that names a profile.
        let refused = parse_ready("lead worker")
            .preview(&fixture.context(false))
            .expect_err("a prompt naming a profile is refused as the launch refuses it");
        assert_eq!(
            refused.to_string(),
            "prompt `worker` looks like another spec cell; did you mean `rimz agents lead,worker`?"
        );

        for multi in ["duo", "claude,codex", "term"] {
            let err = parse_ready(multi)
                .preview(&fixture.context(false))
                .expect_err(&format!("multi/non-agent `{multi}` must fail preview"));
            let msg = err.to_string();
            assert!(
                msg.contains("one agent"),
                "unexpected multi-cell error for `{multi}`: {msg:?}"
            );
        }
    }

    #[test]
    fn preview_resolves_relative_prompt_files_against_context_cwd() {
        let fixture = PreviewFixture::new();
        let process_cwd = std::env::current_dir().unwrap();
        assert_ne!(process_cwd, fixture.project);
        assert!(
            process_cwd.join("Cargo.toml").is_file(),
            "expected Cargo.toml in process cwd {}",
            process_cwd.display()
        );

        std::fs::create_dir_all(fixture.project.join("prompts/dir")).unwrap();
        std::fs::write(fixture.project.join("prompts/system.md"), "System body.").unwrap();
        std::fs::write(fixture.project.join("prompts/append.md"), "Append body.").unwrap();
        let outside_abs = fixture.root.path().join("outside.md");
        std::fs::write(&outside_abs, "Outside body.").unwrap();

        let ctx = fixture.context(false);

        // Relative `--system-prompt-file` and `--append-system-prompt-file` resolve against
        // `ctx.cwd`, and the draft keeps the typed relative spellings.
        let draft = parse_ready(
            "lead --system-prompt-file prompts/system.md --append-system-prompt-file prompts/append.md",
        );
        let preview = draft
            .preview(&ctx)
            .expect("relative prompt files under ctx.cwd should resolve");
        assert_eq!(preview.provider.as_str(), "claude");
        assert_eq!(
            draft.slots().extras,
            [
                "--system-prompt-file",
                "prompts/system.md",
                "--append-system-prompt-file",
                "prompts/append.md",
            ]
        );

        // Absolute prompt files outside `ctx.cwd` still resolve unchanged.
        let abs_query = format!(
            "lead --system-prompt-file {}",
            quote_word(&outside_abs.to_string_lossy())
        );
        parse_ready(&abs_query)
            .preview(&ctx)
            .expect("absolute prompt file should resolve");

        // Missing relative files (including one present in process cwd) and directories refuse.
        let missing_cases = [
            (
                "lead --system-prompt-file prompts/missing.md",
                "--system-prompt-file",
                fixture.project.join("prompts/missing.md"),
            ),
            (
                "lead --append-system-prompt-file prompts/missing.md",
                "--append-system-prompt-file",
                fixture.project.join("prompts/missing.md"),
            ),
            (
                "lead --system-prompt-file Cargo.toml",
                "--system-prompt-file",
                fixture.project.join("Cargo.toml"),
            ),
        ];
        for (query, flag, path) in &missing_cases {
            let launch_err = rimz::launcher::resolve::resolve_launch_prompt_file(Some(path), flag)
                .expect_err("real launch resolver must fail on missing prompt file");
            let expected = crate::cli::render::error_line(&launch_err);
            let err = parse_ready(query)
                .preview(&ctx)
                .expect_err("missing relative prompt file must refuse");
            assert_eq!(err, PreviewError::Refused(expected), "query={query}");
        }

        let not_dir_err = parse_ready("lead --system-prompt-file prompts/system.md/child.md")
            .preview(&ctx)
            .expect_err("non-NotFound I/O error on prompt path must fail preview");
        match not_dir_err {
            PreviewError::Failed { reason, detail } => {
                assert_eq!(
                    reason,
                    format!(
                        "reading --system-prompt-file `{}`",
                        fixture.project.join("prompts/system.md/child.md").display()
                    )
                );
                assert!(
                    detail.is_some(),
                    "non-NotFound I/O error must keep underlying cause detail"
                );
            }
            other => panic!("expected PreviewError::Failed for ENOTDIR, got {other:?}"),
        }

        let dir_err = parse_ready("lead --system-prompt-file prompts/dir")
            .preview(&ctx)
            .expect_err("directory at relative prompt path must fail");
        assert_eq!(
            dir_err,
            PreviewError::Refused(format!(
                "--system-prompt-file `{}` is not a regular file",
                fixture.project.join("prompts/dir").display()
            ))
        );
    }

    #[test]
    fn preview_populates_model_source_effort_asked_baseline_mode_and_fast() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(project.join(".rimz")).unwrap();
        std::fs::create_dir(root.path().join("agents")).unwrap();
        std::fs::create_dir(root.path().join("teams")).unwrap();
        for (rel, content) in [
            (
                "agents/claude.md",
                "---\ndescription: Claude base\ntools: [Read]\nmodel: sonnet\neffort: medium\n---\nClaude house.",
            ),
            (
                "agents/lead.md",
                "---\ndescription: Lead\nharness: claude\nmodel: opus\neffort: high\nmode: ask\nfast: true\ntools: [Read]\n---\nLead craft.",
            ),
            (
                "agents/agy_max.md",
                "---\ndescription: Agy max\nharness: antigravity\nmodel: neon\neffort: max\ntools: [Read]\n---\nAgy max.",
            ),
            (
                "agents/agy_xhigh.md",
                "---\ndescription: Agy xhigh\nharness: antigravity\nmodel: neon\neffort: xhigh\ntools: [Read]\n---\nAgy xhigh.",
            ),
            (
                "agents/carbon_xhigh.md",
                "---\ndescription: Carbon xhigh\nharness: antigravity\nmodel: carbon\neffort: xhigh\ntools: [Read]\n---\nCarbon xhigh.",
            ),
            (
                "teams/duo.md",
                "---\ndescription: Two-seat team\nleader: alpha\nstages: [Work]\nroles:\n  - profile: lead\n    role: alpha\n    model: sonnet\n    owns: [Work]\n---\nTeam.\n",
            ),
        ] {
            std::fs::write(root.path().join(rel), content).unwrap();
        }
        let config_toml = "[tiers]\nsenior = ['opus', 'astra']\n";
        std::fs::write(root.path().join("config.toml"), config_toml).unwrap();
        let machine =
            MachineConfig::parse_text(&root.path().join("config.toml"), config_toml, root.path())
                .unwrap();
        let effective =
            rimz::config::effective::load_with_roots(&machine, &project, root.path()).unwrap();
        let ctx = PreviewContext {
            snapshot: None,
            machine: &machine,
            effective: &effective,
            room: None,
            lane: None,
            cwd: &project,
            repo_root: None,
            now: preview_now(),
        };

        let plain = parse_ready("lead").preview(&ctx).expect("lead preview");
        assert_eq!(
            plain.model_source,
            Some(TuningSource::Profile("lead".to_owned()))
        );
        assert_eq!(plain.effort.as_deref(), Some("high"));
        assert_eq!(plain.effort_baseline.as_deref(), Some("high"));
        assert_eq!(plain.effort_asked, None);
        assert_eq!(
            plain.mode,
            Some(PreviewMode {
                requested: rimz::agents::PermissionMode::Ask,
                effective: rimz::agents::PermissionMode::Ask,
                source: Some(TuningSource::Profile("lead".to_owned())),
            })
        );
        assert_eq!(
            plain.fast,
            Some(PreviewFast {
                state: PreviewFastState::On,
                source: Some(TuningSource::Profile("lead".to_owned())),
            })
        );

        let kind_base = parse_ready("claude").preview(&ctx).expect("claude preview");
        assert_eq!(
            kind_base.model_source,
            Some(TuningSource::KindBase(AgentKind::new_unchecked("claude")))
        );
        assert_eq!(kind_base.effort.as_deref(), Some("medium"));
        assert_eq!(kind_base.effort_baseline.as_deref(), Some("medium"));
        assert_eq!(
            kind_base.mode,
            Some(PreviewMode {
                requested: rimz::agents::PermissionMode::Auto,
                effective: rimz::agents::PermissionMode::Auto,
                source: None,
            })
        );
        assert_eq!(
            kind_base.fast,
            Some(PreviewFast {
                state: PreviewFastState::Off,
                source: None,
            })
        );

        let bare_amp = parse_ready("amp").preview(&ctx).expect("amp preview");
        assert_eq!(bare_amp.model, None);
        assert_eq!(bare_amp.model_source, None);
        assert_eq!(bare_amp.effort, None);
        assert_eq!(bare_amp.effort_baseline, None);

        let role = parse_ready("duo.alpha")
            .preview(&ctx)
            .expect("role preview");
        assert_eq!(
            role.model_source,
            Some(TuningSource::Profile("duo.alpha".to_owned()))
        );

        let flagged = parse_ready("lead --model astra --effort low --yolo --no-fast")
            .preview(&ctx)
            .expect("flagged preview");
        assert_eq!(flagged.model_source, Some(TuningSource::Flag("--model")));
        assert_eq!(flagged.effort.as_deref(), Some("low"));
        assert_eq!(flagged.effort_source, Some(TuningSource::Flag("--effort")));
        assert_eq!(flagged.effort_baseline.as_deref(), Some("high"));
        assert_eq!(flagged.effort_asked, None);
        assert_eq!(
            flagged.mode,
            Some(PreviewMode {
                requested: rimz::agents::PermissionMode::Yolo,
                effective: rimz::agents::PermissionMode::Yolo,
                source: Some(TuningSource::Flag("--yolo")),
            })
        );
        assert_eq!(
            flagged.fast,
            Some(PreviewFast {
                state: PreviewFastState::Off,
                source: Some(TuningSource::Flag("--no-fast")),
            })
        );

        let tiered = parse_ready("lead --tier senior")
            .preview(&ctx)
            .expect("tier preview");
        assert_eq!(tiered.model_source, Some(TuningSource::Flag("--tier")));

        let lowered = parse_ready("agy_max")
            .preview(&ctx)
            .expect("agy_max preview");
        assert_eq!(lowered.effort.as_deref(), Some("xhigh"));
        assert_eq!(
            lowered.effort_source,
            Some(TuningSource::Profile("agy_max".to_owned()))
        );
        assert_eq!(lowered.effort_asked.as_deref(), Some("max"));
        assert_eq!(lowered.effort_baseline.as_deref(), Some("xhigh"));
        assert_eq!(
            lowered.fast,
            Some(PreviewFast {
                state: PreviewFastState::Unsupported,
                source: None,
            })
        );

        let clamped = parse_ready("agy_xhigh --model carbon")
            .preview(&ctx)
            .expect("clamped preview");
        assert_eq!(clamped.effort.as_deref(), Some("high"));
        assert_eq!(
            clamped.effort_source,
            Some(TuningSource::Profile("agy_xhigh".to_owned()))
        );
        assert_eq!(clamped.effort_asked.as_deref(), Some("xhigh"));
        assert_eq!(clamped.effort_baseline.as_deref(), Some("high"));
        assert!(
            !clamped
                .warnings
                .iter()
                .any(|w| matches!(w, PreviewWarning::ModelMayRefuseEffort { .. })),
            "clamped effort is in range and must not emit may-refuse: {:?}",
            clamped.warnings
        );

        let explicit_may_refuse = parse_ready("agy_xhigh --model carbon --effort xhigh")
            .preview(&ctx)
            .expect("explicit may-refuse preview");
        assert_eq!(explicit_may_refuse.effort.as_deref(), Some("xhigh"));
        assert_eq!(
            explicit_may_refuse.effort_source,
            Some(TuningSource::Flag("--effort"))
        );
        assert_eq!(explicit_may_refuse.effort_asked, None);
        assert_eq!(explicit_may_refuse.effort_baseline.as_deref(), Some("high"));
        assert!(
            explicit_may_refuse
                .warnings
                .contains(&PreviewWarning::ModelMayRefuseEffort {
                    model: "carbon".to_owned(),
                    effort: "xhigh".to_owned(),
                }),
            "expected ModelMayRefuseEffort warning, got: {:?}",
            explicit_may_refuse.warnings
        );

        let profile_may_refuse = parse_ready("carbon_xhigh")
            .preview(&ctx)
            .expect("profile may-refuse preview");
        assert_eq!(profile_may_refuse.effort.as_deref(), Some("xhigh"));
        assert!(
            profile_may_refuse
                .warnings
                .contains(&PreviewWarning::ModelMayRefuseEffort {
                    model: "carbon".to_owned(),
                    effort: "xhigh".to_owned(),
                }),
            "expected ModelMayRefuseEffort warning from profile, got: {:?}",
            profile_may_refuse.warnings
        );

        let dropped = parse_ready("agy_xhigh --model gemini-pro-orchestrator-neon")
            .preview(&ctx)
            .expect("orchestrator preview");
        assert_eq!(dropped.effort, None);
        assert_eq!(dropped.effort_source, None);
        assert_eq!(dropped.effort_asked.as_deref(), Some("xhigh"));
        assert_eq!(dropped.effort_baseline, None);

        let remapped = parse_ready("opencode --ask --fast")
            .preview(&ctx)
            .expect("opencode remap preview");
        assert_eq!(
            remapped.mode,
            Some(PreviewMode {
                requested: rimz::agents::PermissionMode::Ask,
                effective: rimz::agents::PermissionMode::Auto,
                source: Some(TuningSource::Flag("--ask")),
            })
        );
        assert_eq!(
            remapped.fast,
            Some(PreviewFast {
                state: PreviewFastState::Unsupported,
                source: None,
            })
        );

        let codex_remap = parse_ready("codex --auto-approve --fast")
            .preview(&ctx)
            .expect("codex auto-approve preview");
        assert_eq!(
            codex_remap.mode,
            Some(PreviewMode {
                requested: rimz::agents::PermissionMode::AutoApprove,
                effective: rimz::agents::PermissionMode::Auto,
                source: Some(TuningSource::Flag("--auto-approve")),
            })
        );
        assert_eq!(
            codex_remap.fast,
            Some(PreviewFast {
                state: PreviewFastState::On,
                source: Some(TuningSource::Flag("--fast")),
            })
        );

        let yolo_remap = parse_ready("pi --auto-approve --fast")
            .preview(&ctx)
            .expect("pi auto-approve preview");
        assert_eq!(
            yolo_remap.mode,
            Some(PreviewMode {
                requested: rimz::agents::PermissionMode::AutoApprove,
                effective: rimz::agents::PermissionMode::Yolo,
                source: Some(TuningSource::Flag("--auto-approve")),
            })
        );
        assert_eq!(
            yolo_remap.fast,
            Some(PreviewFast {
                state: PreviewFastState::On,
                source: Some(TuningSource::Flag("--fast")),
            })
        );
    }

    #[test]
    fn preview_populates_account_layers_cached_status_and_account_warnings() {
        use rimz::agents::account::{AccountsCache, ProviderRecord, RecordedLogin};

        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let work_home = root.path().join("claude-work");
        let team_home = root.path().join("claude-team");
        std::fs::create_dir_all(project.join(".rimz")).unwrap();
        std::fs::create_dir_all(&work_home).unwrap();
        std::fs::create_dir_all(&team_home).unwrap();
        std::fs::create_dir(root.path().join("agents")).unwrap();
        std::fs::write(
            root.path().join("agents/lead.md"),
            "---\ndescription: Lead\nharness: claude\nmodel: opus\neffort: high\ntools: [Read]\n---\nLead craft.",
        )
        .unwrap();
        let config_toml = format!(
            "[accounts.claude.work]\nhome = '{}'\n[accounts.claude.team]\nhome = '{}'\n",
            work_home.display(),
            team_home.display(),
        );
        std::fs::write(root.path().join("config.toml"), &config_toml).unwrap();
        let mut machine =
            MachineConfig::parse_text(&root.path().join("config.toml"), &config_toml, root.path())
                .unwrap();
        let effective =
            rimz::config::effective::load_with_roots(&machine, &project, root.path()).unwrap();
        let id = WorkspaceId::from_project_root(&project);
        let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
        let state = StatePaths::under(id.clone(), root.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        state.ensure_dirs().unwrap();

        let now = preview_now();
        let no_room_ctx = PreviewContext {
            snapshot: None,
            machine: &machine,
            effective: &effective,
            room: None,
            lane: None,
            cwd: &project,
            repo_root: None,
            now,
        };
        let without_room = parse_ready("lead")
            .preview(&no_room_ctx)
            .expect("no-room preview");
        assert_eq!(without_room.account, None);

        let room_ctx = PreviewContext {
            room: Some((&runtime, &state)),
            ..no_room_ctx
        };
        let default_key = rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude"));
        let work_key = rimz::ids::LoginKey {
            kind: AgentKind::new_unchecked("claude"),
            name: "work".parse().unwrap(),
        };
        let team_key = rimz::ids::LoginKey {
            kind: AgentKind::new_unchecked("claude"),
            name: "team".parse().unwrap(),
        };

        let cold = parse_ready("lead")
            .preview(&room_ctx)
            .expect("cold preview");
        assert_eq!(
            cold.account,
            Some(PreviewAccount {
                login: default_key.clone(),
                layer: AccountLayer::ProviderDefault,
                status: rimz::harness::plan::CachedAccountStatus::Unknown,
                checked_at: None,
            })
        );
        assert!(
            !cold
                .warnings
                .iter()
                .any(|w| matches!(w, PreviewWarning::AccountUnavailable { .. }))
        );

        let checked_ms = (now.as_millisecond() - 60_000) as u64;
        let checked_at = jiff::Timestamp::from_millisecond(checked_ms as i64).unwrap();
        rimz::disk::atomic::write_temp_then_rename_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: [
                    (
                        default_key.clone(),
                        ProviderRecord {
                            probed_at_ms: checked_ms,
                            ok: true,
                            login: Some(RecordedLogin::LoggedIn),
                            login_at_ms: Some(checked_ms),
                            ..Default::default()
                        },
                    ),
                    (
                        work_key.clone(),
                        ProviderRecord {
                            probed_at_ms: checked_ms,
                            ok: true,
                            login: Some(RecordedLogin::LoggedOut),
                            login_at_ms: Some(checked_ms),
                            ..Default::default()
                        },
                    ),
                    (
                        team_key.clone(),
                        ProviderRecord {
                            probed_at_ms: checked_ms,
                            ok: true,
                            login: Some(RecordedLogin::LoggedIn),
                            login_at_ms: Some(checked_ms),
                            ..Default::default()
                        },
                    ),
                ]
                .into(),
            },
        )
        .unwrap();

        let ready = parse_ready("lead")
            .preview(&room_ctx)
            .expect("ready preview");
        assert_eq!(
            ready.account,
            Some(PreviewAccount {
                login: default_key.clone(),
                layer: AccountLayer::ProviderDefault,
                status: rimz::harness::plan::CachedAccountStatus::Ready,
                checked_at: Some(checked_at),
            })
        );

        let flagged = parse_ready("lead --account work")
            .preview(&room_ctx)
            .expect("flagged account preview");
        assert_eq!(
            flagged.account,
            Some(PreviewAccount {
                login: work_key.clone(),
                layer: AccountLayer::Flag,
                status: rimz::harness::plan::CachedAccountStatus::Unavailable(
                    rimz::agents::TierSkipReason::LoggedOut,
                ),
                checked_at: Some(checked_at),
            })
        );
        assert!(
            flagged
                .warnings
                .contains(&PreviewWarning::AccountUnavailable {
                    login: work_key.clone(),
                    reason: rimz::agents::TierSkipReason::LoggedOut,
                    checked_at: Some(checked_at),
                }),
            "expected AccountUnavailable under --account, got: {:?}",
            flagged.warnings
        );

        let reset = now + jiff::SignedDuration::from_hours(1);
        rimz::disk::atomic::write_temp_then_rename_cache(
            &rimz::agents::account::RateLimitsCache::shared_path(&runtime),
            &rimz::agents::account::RateLimitsCache {
                entries: [(
                    team_key.clone().into(),
                    rimz::agents::account::RateLimitCacheEntry {
                        limits: rimz::agents::AgentRateLimits {
                            windows: vec![rimz::agents::RateLimitWindow {
                                scope: Some(rimz::agents::RateLimitWindowScope {
                                    id: "model:opus".to_owned(),
                                    label: "opus".to_owned(),
                                }),
                                used_percentage: Some(100),
                                duration_mins: Some(300),
                                resets_at: Some(reset),
                                ..Default::default()
                            }],
                        },
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        )
        .unwrap();

        let record_json = serde_json::json!({
            "layout": 2,
            "workspace_id": id.as_str(),
            "project_root": project,
            "session_name": "test-room",
            "pins": { "claude": "team" },
            "updated_at": now.to_string(),
        });
        std::fs::write(
            &state.workspace_record,
            serde_json::to_vec(&record_json).unwrap(),
        )
        .unwrap();

        let pinned = parse_ready("lead")
            .preview(&room_ctx)
            .expect("room pin preview");
        assert_eq!(
            pinned.account,
            Some(PreviewAccount {
                login: team_key.clone(),
                layer: AccountLayer::RoomPin,
                status: rimz::harness::plan::CachedAccountStatus::Unavailable(
                    rimz::agents::TierSkipReason::Exhausted { until: Some(reset) },
                ),
                checked_at: Some(checked_at),
            })
        );
        assert!(
            pinned
                .warnings
                .contains(&PreviewWarning::AccountUnavailable {
                    login: team_key.clone(),
                    reason: rimz::agents::TierSkipReason::Exhausted { until: Some(reset) },
                    checked_at: Some(checked_at),
                }),
            "expected exhausted AccountUnavailable on pinned account, got: {:?}",
            pinned.warnings
        );

        std::fs::remove_file(&state.workspace_record).unwrap();
        machine
            .accounts
            .use_accounts
            .insert(AgentKind::new_unchecked("claude"), "work".parse().unwrap());
        let machine_ctx = PreviewContext {
            snapshot: None,
            machine: &machine,
            effective: &effective,
            room: Some((&runtime, &state)),
            lane: None,
            cwd: &project,
            repo_root: None,
            now,
        };
        let machine_default = parse_ready("lead")
            .preview(&machine_ctx)
            .expect("machine default preview");
        assert_eq!(
            machine_default.account,
            Some(PreviewAccount {
                login: work_key,
                layer: AccountLayer::Machine,
                status: rimz::harness::plan::CachedAccountStatus::Unavailable(
                    rimz::agents::TierSkipReason::LoggedOut,
                ),
                checked_at: Some(checked_at),
            })
        );
        assert_eq!(
            AccountLayer::from(rimz::agents::LoginSource::Project),
            AccountLayer::Project
        );
    }

    #[test]
    fn preview_classifies_room_account_selection_refusals_vs_trust_and_io_failures() {
        let fixture = PreviewFixture::new();
        fixture.state.ensure_dirs().unwrap();
        let now = preview_now();
        let id = WorkspaceId::from_project_root(&fixture.project);
        let ctx = fixture.context(true);

        let record_json = serde_json::json!({
            "layout": 2,
            "workspace_id": id.as_str(),
            "project_root": fixture.project,
            "session_name": "test-room",
            "pins": { "claude": "deleted" },
            "updated_at": now.to_string(),
        });
        std::fs::write(
            &fixture.state.workspace_record,
            serde_json::to_vec(&record_json).unwrap(),
        )
        .unwrap();

        let launch_err = rimz::agents::room_accounts(
            &fixture.state.workspace_record,
            Some(&fixture.project),
            &fixture.machine,
        )
        .expect("record is readable")
        .login(
            &AgentKind::new_unchecked("claude"),
            &fixture.machine.accounts,
        )
        .expect_err("launch refuses deleted room pin");

        let deleted_pin = parse_ready("lead")
            .preview(&ctx)
            .expect_err("deleted room pin must fail preview");
        assert_eq!(
            deleted_pin,
            PreviewError::Refused(launch_err.to_string()),
            "deleted room pin must classify as Refused with the launch message"
        );

        std::fs::remove_file(&fixture.state.workspace_record).unwrap();
        std::fs::write(
            fixture.project.join(".rimz/config.toml"),
            "[accounts]\nclaude = \"work\"\n",
        )
        .unwrap();
        let untrusted = parse_ready("lead")
            .preview(&ctx)
            .expect_err("untrusted project account config must fail preview");
        assert!(
            matches!(untrusted, PreviewError::Failed { ref reason, .. } if reason.contains("rimz trust grant account:claude")),
            "project trust prompt must stay Failed, never Refused, got: {untrusted:?}"
        );

        std::fs::remove_file(fixture.project.join(".rimz/config.toml")).unwrap();
        std::fs::create_dir_all(&fixture.state.workspace_record).unwrap();
        let unreadable_record = parse_ready("lead")
            .preview(&ctx)
            .expect_err("unreadable workspace record must fail preview");
        assert!(
            matches!(unreadable_record, PreviewError::Failed { .. }),
            "workspace record I/O error must stay Failed, got: {unreadable_record:?}"
        );
    }

    #[test]
    fn preview_classifies_explicit_named_worktree_and_swallows_probe_failures() {
        let git_ok = std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
        if !git_ok {
            return;
        }
        let fixture = PreviewFixture::new();
        let non_repo = fixture.root.path().join("not-a-repo");
        std::fs::create_dir_all(&non_repo).unwrap();

        let run_git = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&fixture.project, &["init", "-q", "-b", "main"]);
        std::fs::write(fixture.project.join("README.md"), "hello\n").unwrap();
        run_git(&fixture.project, &["add", "README.md"]);
        run_git(&fixture.project, &["commit", "-q", "-m", "init"]);

        let wt_config = &fixture.machine.agents.worktree;
        rimz::worktree::create(
            &fixture.project,
            wt_config,
            Some("managed-tree"),
            None,
            None,
            false,
            rimz::worktree::LaunchBase::Configured,
        )
        .expect("create managed worktree");
        let unmanaged_path =
            rimz::worktree::worktree_path(&fixture.project, wt_config, "unmanaged-tree").unwrap();
        std::fs::create_dir_all(unmanaged_path.parent().unwrap()).unwrap();
        run_git(
            &fixture.project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "unmanaged-tree",
                unmanaged_path.to_str().unwrap(),
            ],
        );

        let with_repo = PreviewContext {
            repo_root: Some(&fixture.project),
            ..fixture.context(false)
        };
        assert_eq!(
            parse_ready("lead -w fresh-tree")
                .preview(&with_repo)
                .expect("new worktree")
                .place,
            Some(rimz::worktree::WorktreeClass::New)
        );
        assert_eq!(
            parse_ready("lead -w managed-tree")
                .preview(&with_repo)
                .expect("managed worktree")
                .place,
            Some(rimz::worktree::WorktreeClass::Managed)
        );
        assert_eq!(
            parse_ready("lead -w unmanaged-tree")
                .preview(&with_repo)
                .expect("unmanaged worktree")
                .place,
            Some(rimz::worktree::WorktreeClass::Unmanaged)
        );
        assert_eq!(
            parse_ready("lead -w")
                .preview(&with_repo)
                .expect("generated worktree")
                .place,
            None
        );
        assert_eq!(
            parse_ready(&format!(
                "lead --cwd {}",
                quote_word(&fixture.project.to_string_lossy())
            ))
            .preview(&with_repo)
            .expect("cwd place")
            .place,
            None
        );
        assert_eq!(
            parse_ready("lead -w fresh-tree")
                .preview(&fixture.context(false))
                .expect("no repo_root")
                .place,
            None
        );

        let broken_repo = PreviewContext {
            repo_root: Some(&non_repo),
            ..fixture.context(false)
        };
        assert_eq!(
            parse_ready("lead -w fresh-tree")
                .preview(&broken_repo)
                .expect("probe failure must never error preview")
                .place,
            None
        );
    }

    #[test]
    fn preview_refuses_worktree_name_and_non_linked_directory_errors() {
        let git_ok = std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
        if !git_ok {
            return;
        }
        let fixture = PreviewFixture::new();
        let run_git = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&fixture.project, &["init", "-q", "-b", "main"]);
        std::fs::write(fixture.project.join("README.md"), "hello\n").unwrap();
        run_git(&fixture.project, &["add", "README.md"]);
        run_git(&fixture.project, &["commit", "-q", "-m", "init"]);

        let wt_config = &fixture.machine.agents.worktree;
        let plain_dir =
            rimz::worktree::worktree_path(&fixture.project, wt_config, "plain-dir").unwrap();
        std::fs::create_dir_all(&plain_dir).unwrap();

        let with_repo = PreviewContext {
            repo_root: Some(&fixture.project),
            ..fixture.context(false)
        };

        let expected_trunk = rimz::worktree::WorktreeErr::TrunkName.to_string();
        let expected_invalid =
            rimz::worktree::WorktreeErr::InvalidName("#bad".to_owned()).to_string();
        let expected_not_linked = rimz::worktree::WorktreeErr::NotLinkedWorktree {
            path: plain_dir,
            repo_root: fixture.project.clone(),
        }
        .to_string();

        let team_draft_root = match TeamDraft::parse("duo#root") {
            TeamDraftParse::Ready(draft) => draft,
            other => panic!("expected Ready for duo#root, got {other:?}"),
        };
        let team_draft_plain = match TeamDraft::parse("duo#plain-dir") {
            TeamDraftParse::Ready(draft) => draft,
            other => panic!("expected Ready for duo#plain-dir, got {other:?}"),
        };

        let actual = vec![
            (
                "agent -w root",
                parse_ready("lead -w root")
                    .preview(&with_repo)
                    .map(|p| p.place),
            ),
            (
                "agent -w #bad",
                parse_ready("lead -w '#bad'")
                    .preview(&with_repo)
                    .map(|p| p.place),
            ),
            (
                "agent -w plain-dir",
                parse_ready("lead -w plain-dir")
                    .preview(&with_repo)
                    .map(|p| p.place),
            ),
            (
                "team duo#root",
                team_draft_root
                    .preview_seat("alpha", &with_repo)
                    .map(|p| p.place),
            ),
            (
                "team duo#plain-dir",
                team_draft_plain
                    .preview_seat("alpha", &with_repo)
                    .map(|p| p.place),
            ),
        ];
        let expected = vec![
            (
                "agent -w root",
                Err(PreviewError::Refused(expected_trunk.clone())),
            ),
            (
                "agent -w #bad",
                Err(PreviewError::Refused(expected_invalid)),
            ),
            (
                "agent -w plain-dir",
                Err(PreviewError::Refused(expected_not_linked.clone())),
            ),
            ("team duo#root", Err(PreviewError::Refused(expected_trunk))),
            (
                "team duo#plain-dir",
                Err(PreviewError::Refused(expected_not_linked)),
            ),
        ];
        assert_eq!(actual, expected);
    }

    #[test]
    fn preview_warning_short_and_display_cover_all_variants() {
        let now = jiff::Timestamp::from_second(2_000_000_000).unwrap();
        let checked = now - jiff::SignedDuration::from_mins(5);
        let until = now + jiff::SignedDuration::from_hours(2);
        let clock = rimz::theme::fmt::local_clock(until, now, &jiff::tz::TimeZone::system());
        let login = rimz::ids::LoginKey {
            kind: AgentKind::new_unchecked("claude"),
            name: "work".parse().unwrap(),
        };

        let logged_out_checked = PreviewWarning::AccountUnavailable {
            login: login.clone(),
            reason: rimz::agents::TierSkipReason::LoggedOut,
            checked_at: Some(checked),
        };
        assert_eq!(
            logged_out_checked.row(),
            Some(rimz::harness::plan::WarningRow::Account)
        );
        assert_eq!(
            logged_out_checked.short(now).as_deref(),
            Some("claude@work is logged out (checked 5m ago)")
        );
        assert_eq!(
            logged_out_checked.to_string(),
            "warning: claude@work: logged out"
        );

        let logged_out_unchecked = PreviewWarning::AccountUnavailable {
            login: login.clone(),
            reason: rimz::agents::TierSkipReason::LoggedOut,
            checked_at: None,
        };
        assert_eq!(
            logged_out_unchecked.short(now).as_deref(),
            Some("claude@work is logged out")
        );

        let exhausted = PreviewWarning::AccountUnavailable {
            login: login.clone(),
            reason: rimz::agents::TierSkipReason::Exhausted { until: Some(until) },
            checked_at: Some(checked),
        };
        assert_eq!(
            exhausted.short(now),
            Some(format!("claude@work is out until {clock}"))
        );

        let exhausted_no_until = PreviewWarning::AccountUnavailable {
            login: login.clone(),
            reason: rimz::agents::TierSkipReason::Exhausted { until: None },
            checked_at: None,
        };
        assert_eq!(
            exhausted_no_until.short(now).as_deref(),
            Some("claude@work is exhausted")
        );

        let daily_cap = PreviewWarning::AccountUnavailable {
            login: login.clone(),
            reason: rimz::agents::TierSkipReason::DailyCap {
                spend_usd: serde_json::Number::from(12),
                cap_usd: serde_json::Number::from(10),
                window: None,
            },
            checked_at: None,
        };
        assert_eq!(
            daily_cap.short(now).as_deref(),
            Some("claude@work is at its daily cap")
        );

        let monthly_cap = PreviewWarning::AccountUnavailable {
            login: login.clone(),
            reason: rimz::agents::TierSkipReason::DailyCap {
                spend_usd: serde_json::Number::from(55),
                cap_usd: serde_json::Number::from(50),
                window: Some(rimz::agents::BudgetWindow::Month),
            },
            checked_at: None,
        };
        assert_eq!(
            monthly_cap.short(now).as_deref(),
            Some("claude@work is at its monthly cap")
        );

        let may_refuse = PreviewWarning::ModelMayRefuseEffort {
            model: "carbon".to_owned(),
            effort: "xhigh".to_owned(),
        };
        assert_eq!(
            may_refuse.row(),
            Some(rimz::harness::plan::WarningRow::Effort)
        );
        assert_eq!(
            may_refuse.short(now).as_deref(),
            Some("carbon may refuse effort xhigh")
        );
        assert_eq!(
            may_refuse.to_string(),
            "warning: carbon may refuse effort xhigh"
        );

        let finalize = PreviewWarning::Finalize(LaunchFinalizeWarning::AutoApproveRunsAsYolo {
            profile: "coder".to_owned(),
            agent: "codex",
        });
        assert_eq!(finalize.row(), Some(rimz::harness::plan::WarningRow::Mode));
        assert_eq!(
            finalize.short(now).as_deref(),
            Some("auto-approve runs as yolo on codex")
        );
        assert_eq!(
            finalize.to_string(),
            "warning: `coder`: auto-approve runs as yolo on codex"
        );
    }

    #[test]
    fn preview_error_splits_launch_refusals_from_preview_failures() {
        let fixture = PreviewFixture::new();
        let no_room = fixture.context(false);
        let with_room = fixture.context(true);

        for refused_query in [
            "no-such-profile",
            "lead --harness codex",
            "antigravity --effort bogus",
            "lead worker",
            "lead --account ghost",
        ] {
            let err = parse_ready(refused_query)
                .preview(&no_room)
                .expect_err(&format!("expected refusal for `{refused_query}`"));
            assert!(
                matches!(err, PreviewError::Refused(_)),
                "expected PreviewError::Refused for `{refused_query}`, got {err:?}"
            );
        }

        for non_single in ["duo", "claude,codex", "term"] {
            let err = parse_ready(non_single)
                .preview(&no_room)
                .expect_err(&format!("expected preview failure for `{non_single}`"));
            assert!(
                matches!(err, PreviewError::Failed { detail: None, .. }),
                "launchable non-single spec `{non_single}` must be PreviewError::Failed with no source detail, got {err:?}"
            );
        }

        let accounts_path = fixture.runtime.shared_accounts_path();
        std::fs::write(&accounts_path, "{corrupt").unwrap();
        let corrupt_accounts = parse_ready("lead")
            .preview(&with_room)
            .expect_err("corrupt accounts.json must fail preview");
        assert_eq!(corrupt_accounts.to_string(), "account cache unreadable");
        match corrupt_accounts {
            PreviewError::Failed { reason, detail } => {
                assert_eq!(reason, "account cache unreadable");
                let detail = detail.expect("corrupt accounts.json must keep path and parse cause");
                assert!(
                    detail.contains(&accounts_path.display().to_string()),
                    "detail must include accounts cache path: {detail}"
                );
            }
            other => panic!("corrupt accounts.json must be PreviewError::Failed, got {other:?}"),
        }
        std::fs::remove_file(&accounts_path).unwrap();

        fixture.state.ensure_dirs().unwrap();
        std::fs::write(&fixture.state.workspace_record, "{corrupt").unwrap();
        let corrupt_record = parse_ready("lead")
            .preview(&with_room)
            .expect_err("corrupt workspace.json must fail preview");
        assert!(
            matches!(
                &corrupt_record,
                PreviewError::Failed {
                    detail: Some(_),
                    ..
                }
            ),
            "corrupt workspace.json must be PreviewError::Failed with detail, got {corrupt_record:?}"
        );
    }

    fn preview_now() -> jiff::Timestamp {
        jiff::Timestamp::from_second(2_000_000_000).unwrap()
    }

    #[test]
    fn preview_uses_injected_ctx_now_for_account_freshness_and_tier_availability() {
        use rimz::agents::account::{
            AccountProbeError, AccountsCache, ProviderRecord, RecordedLogin,
        };

        let fixture = PreviewFixture::new();
        let base_now = preview_now();
        let checked_ms = base_now.as_millisecond() as u64;
        let ttl_secs = 10 * 60;
        let default_key = rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude"));

        rimz::disk::atomic::write_temp_then_rename_cache(
            &fixture.runtime.shared_accounts_path(),
            &AccountsCache {
                logins: [(
                    default_key.clone(),
                    ProviderRecord {
                        probed_at_ms: checked_ms,
                        ok: false,
                        consecutive_failures: 1,
                        probe_error: Some(AccountProbeError::SpawnFailed),
                        login: Some(RecordedLogin::LoggedIn),
                        login_at_ms: Some(checked_ms),
                        ..Default::default()
                    },
                )]
                .into(),
            },
        )
        .unwrap();

        let inside_ctx = PreviewContext {
            now: base_now + jiff::SignedDuration::from_secs(ttl_secs - 60),
            ..fixture.context(true)
        };
        let outside_ctx = PreviewContext {
            now: base_now + jiff::SignedDuration::from_secs(ttl_secs + 60),
            ..fixture.context(true)
        };

        let fresh_agent = parse_ready("lead")
            .preview(&inside_ctx)
            .expect("inside freshness window");
        assert_eq!(
            fresh_agent.account.as_ref().map(|a| &a.status),
            Some(&rimz::harness::plan::CachedAccountStatus::Ready)
        );
        let stale_agent = parse_ready("lead")
            .preview(&outside_ctx)
            .expect("outside freshness window");
        assert_eq!(
            stale_agent.account.as_ref().map(|a| &a.status),
            Some(&rimz::harness::plan::CachedAccountStatus::Unknown)
        );

        let TeamDraftParse::Ready(team_draft) = TeamDraft::parse("duo") else {
            panic!("duo team draft should parse");
        };
        assert_eq!(
            team_draft
                .preview_seat("alpha", &inside_ctx)
                .expect("team seat inside window")
                .account
                .as_ref()
                .map(|a| &a.status),
            Some(&rimz::harness::plan::CachedAccountStatus::Ready)
        );
        assert_eq!(
            team_draft
                .preview_seat("alpha", &outside_ctx)
                .expect("team seat outside window")
                .account
                .as_ref()
                .map(|a| &a.status),
            Some(&rimz::harness::plan::CachedAccountStatus::Unknown)
        );

        let reset = base_now + jiff::SignedDuration::from_hours(1);
        rimz::disk::atomic::write_temp_then_rename_cache(
            &rimz::agents::account::RateLimitsCache::shared_path(&fixture.runtime),
            &rimz::agents::account::RateLimitsCache {
                entries: [(
                    default_key.into(),
                    rimz::agents::account::RateLimitCacheEntry {
                        limits: rimz::agents::AgentRateLimits {
                            windows: vec![rimz::agents::RateLimitWindow {
                                scope: Some(rimz::agents::RateLimitWindowScope {
                                    id: "model:opus".to_owned(),
                                    label: "opus".to_owned(),
                                }),
                                used_percentage: Some(100),
                                duration_mins: Some(300),
                                resets_at: Some(reset),
                                ..Default::default()
                            }],
                        },
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        )
        .unwrap();

        let before_reset = PreviewContext {
            now: reset - jiff::SignedDuration::from_mins(10),
            ..fixture.context(true)
        };
        let after_reset = PreviewContext {
            now: reset + jiff::SignedDuration::from_mins(10),
            ..fixture.context(true)
        };
        let tier_draft = parse_ready("claude --tier senior --effort high");
        let moved = tier_draft.preview(&before_reset).expect("before reset");
        let stayed = tier_draft.preview(&after_reset).expect("after reset");
        assert_eq!(moved.model.as_deref(), Some("astra"));
        assert_eq!(stayed.model.as_deref(), Some("opus"));
        assert_eq!(moved.effort_baseline.as_deref(), Some("low"));
        assert_eq!(stayed.effort_baseline.as_deref(), Some("medium"));
    }

    #[test]
    fn explain_argv_keeps_plan_flags_drops_launch_only_flags_and_parses_through_cli() {
        let draft = parse_ready(
            "lead --model neon --harness agy --effort high --fast --auto-approve \
             --account work --isolation sandbox \
             --system-prompt-file sys.md --append-system-prompt-file a.md --append-system-prompt-file b.md \
             --budget 12.5/day --subagent-profile \
             -w feat --from-trunk -n alpha --new-tab --bg --prompt 'do work' \
             --existing --description desc --report=true --timeout 5m \
             -- --verbose --flag=1",
        );
        let argv = draft.explain_argv();
        assert_eq!(
            argv,
            [
                "agents",
                "explain",
                "lead",
                "--model",
                "neon",
                "--harness",
                "antigravity",
                "--effort",
                "high",
                "--fast",
                "--auto-approve",
                "--account",
                "work",
                "--isolation",
                "sandbox",
                "--system-prompt-file",
                "sys.md",
                "--append-system-prompt-file",
                "a.md",
                "--append-system-prompt-file",
                "b.md",
                "--budget",
                "12.5/day",
                "--subagent-profile",
                "--",
                "--verbose",
                "--flag=1",
            ]
        );
        let cli_args: Vec<&str> = std::iter::once("rimz")
            .chain(argv.iter().map(String::as_str))
            .collect();
        <crate::cli::Cli as clap::Parser>::try_parse_from(&cli_args)
            .expect("explain_argv must parse cleanly through rimz CLI");

        let alt = parse_ready(
            "lead --tier senior --no-fast --ask --budget 5.123 --cwd /tmp --new-pane --channel ch 'positional prompt'",
        );
        let alt_argv = alt.explain_argv();
        assert_eq!(
            alt_argv,
            [
                "agents",
                "explain",
                "lead",
                "--tier",
                "senior",
                "--no-fast",
                "--ask",
                "--budget",
                "5.123",
            ]
        );
        let alt_cli: Vec<&str> = std::iter::once("rimz")
            .chain(alt_argv.iter().map(String::as_str))
            .collect();
        <crate::cli::Cli as clap::Parser>::try_parse_from(&alt_cli)
            .expect("alt explain_argv must parse cleanly through rimz CLI");

        let hyphen = parse_ready(
            "lead --model=-custom --effort=-low --yolo --system-prompt-file=-sys.md --append-system-prompt-file=-app.md",
        );
        let hyphen_argv = hyphen.explain_argv();
        assert_eq!(
            hyphen_argv,
            [
                "agents",
                "explain",
                "lead",
                "--model=-custom",
                "--effort=-low",
                "--yolo",
                "--system-prompt-file=-sys.md",
                "--append-system-prompt-file=-app.md",
            ]
        );
        let hyphen_cli: Vec<&str> = std::iter::once("rimz")
            .chain(hyphen_argv.iter().map(String::as_str))
            .collect();
        <crate::cli::Cli as clap::Parser>::try_parse_from(&hyphen_cli)
            .expect("hyphen explain_argv must parse cleanly through rimz CLI");
    }
}

mod slots_and_edit {
    use super::*;

    #[test]
    fn modeled_arg_ids_exist_on_real_launch_command() {
        let mut cli = <crate::cli::Cli as CommandFactory>::command();
        cli.build();
        let launch_cmd = cli
            .find_subcommand("agents")
            .and_then(|agents| agents.find_subcommand("launch"))
            .expect("Cli defines `agents launch`");
        let missing: Vec<&str> = MODELED_ARG_IDS
            .iter()
            .copied()
            .filter(|id| !launch_cmd.get_arguments().any(|arg| arg.get_id() == *id))
            .collect();
        assert!(
            missing.is_empty(),
            "MODELED_ARG_IDS contains ids absent from `rimz agents launch`: {missing:?}"
        );
        let unmapped: Vec<&str> = MODELED_ARG_IDS
            .iter()
            .copied()
            .filter(|id| !matches!(*id, "spec" | "passthrough") && Slot::from_arg_id(id).is_none())
            .collect();
        assert!(
            unmapped.is_empty(),
            "MODELED_ARG_IDS contains slot ids unmapped by Slot::from_arg_id: {unmapped:?}"
        );

        let signature = |cmd: &clap::Command| {
            let mut args: Vec<_> = cmd
                .get_arguments()
                .map(|arg| {
                    (
                        arg.get_id().as_str().to_owned(),
                        arg.get_long().map(str::to_owned),
                        arg.get_short(),
                        arg.get_visible_aliases()
                            .unwrap_or_default()
                            .into_iter()
                            .map(str::to_owned)
                            .collect::<Vec<_>>(),
                        arg.is_hide_set(),
                        arg.is_require_equals_set(),
                        arg.is_allow_hyphen_values_set(),
                        arg.is_last_set(),
                        arg.is_global_set(),
                        arg_value_bounds(arg),
                    )
                })
                .collect();
            args.sort();
            let mut groups: Vec<_> = cmd
                .get_groups()
                .filter(|group| {
                    !matches!(group.get_id().as_str(), "DraftLaunchCli" | "GlobalFlags")
                })
                .map(|group| {
                    let mut members: Vec<_> =
                        group.get_args().map(|id| id.as_str().to_owned()).collect();
                    members.sort();
                    (
                        group.get_id().as_str().to_owned(),
                        group.is_required_set(),
                        members,
                    )
                })
                .collect();
            groups.sort();
            (args, groups)
        };
        let draft_sig = with_draft_launch_command(|cmd| signature(cmd));
        assert_eq!(
            draft_sig,
            signature(launch_cmd),
            "DraftLaunchCli grammar drifted from `rimz agents launch`"
        );
    }

    #[test]
    fn parse_reuses_cached_command_across_errors_pending_and_ready_without_drift() {
        let probes = [
            "brainstormer --model opus --effort high -w feat --bg 'fix auth'",
            "brainstormer --mod",
            "brainstormer --modle opus",
            "brainstormer --ask --yolo --mod",
            "brainstormer --model",
            "brainstormer --model --yolo",
            "brainstormer --help",
            "",
            "brainstormer --from-pr=42",
            "brainstormer --report=bogus",
            "brainstormer --root /other",
            "brainstormer -- 'trailing --flag'",
        ];
        let baseline: Vec<_> = probes.iter().map(|q| LaunchDraft::parse(q)).collect();
        for _ in 0..5 {
            let repeated: Vec<_> = probes.iter().map(|q| LaunchDraft::parse(q)).collect();
            assert_eq!(repeated, baseline);
        }
    }

    #[test]
    fn launch_flag_value_mode_matches_launch_grammar() {
        for flag in [
            "--model",
            "--tier",
            "--harness",
            "--effort",
            "--name",
            "-n",
            "--worktree",
            "-w",
            "--channel",
            "--cwd",
            "--resume",
            "--append-system-prompt-file",
        ] {
            assert_eq!(
                launch_flag_value_mode(flag),
                LaunchFlagValue::Separate,
                "{flag} should take a separate non-flag value"
            );
        }
        assert_eq!(
            launch_flag_value_mode("--prompt"),
            LaunchFlagValue::SeparateAllowHyphen,
            "--prompt should take a separate value allowing leading hyphens"
        );
        for flag in [
            "--report",
            "--bg",
            "--yolo",
            "--fast",
            "--no-fast",
            "-p",
            "--print",
            "--help",
            "-h",
            "--mux",
            "--root",
            "--color",
            "--model=opus",
            "--unknown",
            "model",
        ] {
            assert_eq!(
                launch_flag_value_mode(flag),
                LaunchFlagValue::None,
                "{flag} should not take a separate value"
            );
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum OwnedPlace {
        Worktree { name: String, from_trunk: bool },
        Cwd(PathBuf),
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct OwnedSlots {
        spec: String,
        model: Option<String>,
        tier: Option<ModelTier>,
        harness: Option<Runtime>,
        effort: Option<String>,
        fast: Option<bool>,
        mode: Option<PermissionMode>,
        place: Option<OwnedPlace>,
        placement: Option<Placement>,
        bg: bool,
        existing: bool,
        name: Option<String>,
        prompt: Option<String>,
        extras: Vec<String>,
    }

    impl OwnedSlots {
        fn from_borrowed(slots: DraftSlots<'_>) -> Self {
            Self {
                spec: slots.spec.to_owned(),
                model: slots.model.map(str::to_owned),
                tier: slots.tier,
                harness: slots.harness,
                effort: slots.effort.map(str::to_owned),
                fast: slots.fast,
                mode: slots.mode,
                place: slots.place.map(|place| match place {
                    DraftPlace::Worktree { name, from_trunk } => OwnedPlace::Worktree {
                        name: name.to_owned(),
                        from_trunk,
                    },
                    DraftPlace::Cwd(path) => OwnedPlace::Cwd(path.to_path_buf()),
                }),
                placement: slots.placement,
                bg: slots.bg,
                existing: slots.existing,
                name: slots.name.map(str::to_owned),
                prompt: slots.prompt.map(str::to_owned),
                extras: slots.extras.to_vec(),
            }
        }

        fn brainstormer() -> Self {
            Self {
                spec: "brainstormer".to_owned(),
                ..Self::default()
            }
        }
    }

    #[test]
    fn slots_read_back_every_canonical_rendering_input() {
        let claude = resolve_harness("claude").unwrap();
        let antigravity = resolve_harness("antigravity").unwrap();

        let cases: Vec<(&str, OwnedSlots)> = vec![
            ("brainstormer", OwnedSlots::brainstormer()),
            (
                "brainstormer 'fix auth' --bg --new-tab -n lead --from-trunk -w palette-m \
             --yolo --fast --effort high --harness claude --model opus \
             --description 'check #1' --budget 5.123 -- --verbose 'two words'",
                OwnedSlots {
                    model: Some("opus".to_owned()),
                    harness: Some(claude),
                    effort: Some("high".to_owned()),
                    fast: Some(true),
                    mode: Some(PermissionMode::Yolo),
                    place: Some(OwnedPlace::Worktree {
                        name: "palette-m".to_owned(),
                        from_trunk: true,
                    }),
                    placement: Some(Placement::NewTab),
                    bg: true,
                    name: Some("lead".to_owned()),
                    prompt: Some("fix auth".to_owned()),
                    extras: vec![
                        "--description".to_owned(),
                        "check #1".to_owned(),
                        "--budget".to_owned(),
                        "5.123".to_owned(),
                    ],
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --bg --new-pane --cwd '/tmp/my dir' --ask --no-fast --tier senior",
                OwnedSlots {
                    tier: Some(ModelTier::Senior),
                    fast: Some(false),
                    mode: Some(PermissionMode::Ask),
                    place: Some(OwnedPlace::Cwd(PathBuf::from("/tmp/my dir"))),
                    placement: Some(Placement::NewPane),
                    bg: true,
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --auto-approve -w --from-trunk",
                OwnedSlots {
                    mode: Some(PermissionMode::AutoApprove),
                    place: Some(OwnedPlace::Worktree {
                        name: String::new(),
                        from_trunk: true,
                    }),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer -w",
                OwnedSlots {
                    place: Some(OwnedPlace::Worktree {
                        name: String::new(),
                        from_trunk: false,
                    }),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --worktree feat --name lead",
                OwnedSlots {
                    place: Some(OwnedPlace::Worktree {
                        name: "feat".to_owned(),
                        from_trunk: false,
                    }),
                    name: Some("lead".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --model ''",
                OwnedSlots {
                    model: Some(String::new()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --effort ''",
                OwnedSlots {
                    effort: Some(String::new()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --prompt ''",
                OwnedSlots {
                    prompt: Some(String::new()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --prompt '-x is broken'",
                OwnedSlots {
                    prompt: Some("-x is broken".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --model=-x --effort=-y",
                OwnedSlots {
                    model: Some("-x".to_owned()),
                    effort: Some("-y".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --description='-a b'",
                OwnedSlots {
                    extras: vec!["--description=-a b".to_owned()],
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --model 'opus[1m]' --prompt '#auth'",
                OwnedSlots {
                    model: Some("opus[1m]".to_owned()),
                    prompt: Some("#auth".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --prompt '~home'",
                OwnedSlots {
                    prompt: Some("~home".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --prompt $'line one\\nline two'",
                OwnedSlots {
                    prompt: Some("line one\nline two".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --prompt $'a\\\\b\\nc\\'d'",
                OwnedSlots {
                    prompt: Some("a\\b\nc'd".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --budget 5.123 --account work --existing",
                OwnedSlots {
                    existing: true,
                    extras: vec![
                        "--budget".to_owned(),
                        "5.123".to_owned(),
                        "--account".to_owned(),
                        "work".to_owned(),
                    ],
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --existing --account work --budget 5.123",
                OwnedSlots {
                    existing: true,
                    extras: vec![
                        "--account".to_owned(),
                        "work".to_owned(),
                        "--budget".to_owned(),
                        "5.123".to_owned(),
                    ],
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --append-system-prompt-file a.md --budget 5.123 --append-system-prompt-file b.md",
                OwnedSlots {
                    extras: vec![
                        "--append-system-prompt-file".to_owned(),
                        "a.md".to_owned(),
                        "--budget".to_owned(),
                        "5.123".to_owned(),
                        "--append-system-prompt-file".to_owned(),
                        "b.md".to_owned(),
                    ],
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --stay true --timeout 10m --isolation scoped --channel docs --subagent-profile",
                OwnedSlots {
                    extras: vec![
                        "--stay".to_owned(),
                        "true".to_owned(),
                        "--timeout".to_owned(),
                        "10m".to_owned(),
                        "--isolation".to_owned(),
                        "scoped".to_owned(),
                        "--channel".to_owned(),
                        "docs".to_owned(),
                        "--subagent-profile".to_owned(),
                    ],
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --stay 15m --report=false --schema string",
                OwnedSlots {
                    extras: vec![
                        "--stay".to_owned(),
                        "15m".to_owned(),
                        "--report=false".to_owned(),
                        "--schema".to_owned(),
                        "string".to_owned(),
                    ],
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --harness agy --model neon",
                OwnedSlots {
                    model: Some("neon".to_owned()),
                    harness: Some(antigravity),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --worktree=-x",
                OwnedSlots {
                    place: Some(OwnedPlace::Worktree {
                        name: "-x".to_owned(),
                        from_trunk: false,
                    }),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --name=-x",
                OwnedSlots {
                    name: Some("-x".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
            (
                "brainstormer --report",
                OwnedSlots {
                    extras: vec!["--report=true".to_owned()],
                    ..OwnedSlots::brainstormer()
                },
            ),
            ("brainstormer -- -- -v", OwnedSlots::brainstormer()),
            (
                "rimz agents launch brainstormer --model opus --prompt 'fix auth'",
                OwnedSlots {
                    model: Some("opus".to_owned()),
                    prompt: Some("fix auth".to_owned()),
                    ..OwnedSlots::brainstormer()
                },
            ),
        ];

        let actual: Vec<(&str, OwnedSlots)> = cases
            .iter()
            .map(|(query, _)| {
                (
                    *query,
                    OwnedSlots::from_borrowed(parse_ready(query).slots()),
                )
            })
            .collect();
        assert_eq!(actual, cases);
    }

    #[test]
    fn existing_slot_parses_renders_canonically_edits_and_is_dropped_from_explain() {
        let draft = parse_ready("brainstormer --budget 5.123 --account work --existing");
        assert!(draft.slots().existing);
        assert_eq!(
            draft.slots().extras,
            ["--budget", "5.123", "--account", "work"]
        );
        assert_eq!(
            draft.command_line(),
            "rimz agents launch brainstormer --existing --budget 5.123 --account work"
        );
        assert!(!draft.explain_argv().iter().any(|arg| arg == "--existing"));

        let ordered = parse_ready("brainstormer -w feat --from-trunk --bg --existing --budget 5");
        assert_eq!(
            ordered.command_line(),
            "rimz agents launch brainstormer -w feat --from-trunk --existing --bg --budget 5"
        );

        assert_eq!(
            set_flag("brain -w feat", Slot::Existing, Some("--existing")),
            "brain -w feat --existing"
        );
        assert_eq!(
            set_flag("brain -w feat --existing --bg", Slot::Existing, None),
            "brain -w feat --bg"
        );
        assert_eq!(
            set_flag(
                "brain -w feat --existing --existing",
                Slot::Existing,
                Some("--existing")
            ),
            "brain -w feat --existing"
        );
        assert_eq!(
            set_flag("brain -w --existing 'fix auth'", Slot::Existing, None),
            "brain --worktree= 'fix auth'"
        );
        assert_eq!(
            set_flag(
                "brain -w feat --existing -- --existing",
                Slot::Existing,
                None
            ),
            "brain -w feat -- --existing"
        );
    }

    #[test]
    fn set_flag_replaces_appends_removes_and_preserves_other_bytes() {
        let cases: &[(&str, &str, Slot, Option<&str>, &str)] = &[
            // Append on empty, whitespace-only, spec-only, trailing space, and flagged queries.
            (
                "empty append",
                "",
                Slot::Model,
                Some("neon"),
                "--model neon",
            ),
            (
                "whitespace-only append",
                "  ",
                Slot::Model,
                Some("neon"),
                "  --model neon",
            ),
            (
                "spec-only append",
                "brain",
                Slot::Model,
                Some("neon"),
                "brain --model neon",
            ),
            (
                "trailing space preserved on append",
                "brain ",
                Slot::Model,
                Some("neon"),
                "brain --model neon ",
            ),
            (
                "append after flags",
                "brain --effort high",
                Slot::Model,
                Some("neon"),
                "brain --effort high --model neon",
            ),
            // Append before `--`; nothing after `--` is ever a slot token.
            (
                "append before passthrough",
                "brain -- --verbose",
                Slot::Model,
                Some("neon"),
                "brain --model neon -- --verbose",
            ),
            (
                "append before leading passthrough",
                "-- --verbose",
                Slot::Model,
                Some("neon"),
                "--model neon -- --verbose",
            ),
            (
                "passthrough decoy flag untouched on set",
                "brain --effort high -- --model opus",
                Slot::Model,
                Some("neon"),
                "brain --effort high --model neon -- --model opus",
            ),
            (
                "passthrough decoy flag untouched on remove",
                "brain -- --model opus",
                Slot::Model,
                None,
                "brain -- --model opus",
            ),
            // Replace in place keeping exact spacing and outside bytes.
            (
                "replace middle keeps surrounding spacing",
                "brain  --model  opus   --effort  high",
                Slot::Model,
                Some("neon"),
                "brain  --model neon   --effort  high",
            ),
            (
                "replace equals spelling",
                "brain --model=opus --effort high",
                Slot::Model,
                Some("neon"),
                "brain --model neon --effort high",
            ),
            (
                "replace leading flag",
                "--model opus --effort high",
                Slot::Model,
                Some("neon"),
                "--model neon --effort high",
            ),
            // Remove (`None`) at start, middle, end, sole token, and absent.
            (
                "remove middle",
                "brain --model opus --effort high",
                Slot::Model,
                None,
                "brain --effort high",
            ),
            (
                "remove end",
                "brain --model opus",
                Slot::Model,
                None,
                "brain",
            ),
            (
                "remove start",
                "--model opus --effort high",
                Slot::Model,
                None,
                "--effort high",
            ),
            ("remove sole token", "--model opus", Slot::Model, None, ""),
            (
                "remove absent is no-op",
                "brain  --effort  high",
                Slot::Model,
                None,
                "brain  --effort  high",
            ),
            // Tier, Harness, Effort spellings.
            (
                "tier equals replace",
                "brain --tier=junior --bg",
                Slot::Tier,
                Some("senior"),
                "brain --tier senior --bg",
            ),
            (
                "harness replace",
                "brain --harness agy",
                Slot::Harness,
                Some("claude"),
                "brain --harness claude",
            ),
            (
                "effort equals remove",
                "brain --effort=high --bg",
                Slot::Effort,
                None,
                "brain --bg",
            ),
            // Fast flag slot (`--fast`, `--no-fast`).
            (
                "fast switch to no-fast",
                "brain --fast --effort high",
                Slot::Fast,
                Some("--no-fast"),
                "brain --no-fast --effort high",
            ),
            (
                "no-fast remove",
                "brain --no-fast",
                Slot::Fast,
                None,
                "brain",
            ),
            // Mode flag slot (`--ask`, `--auto-approve`, `--yolo`).
            (
                "mode switch ask to yolo",
                "brain --ask --bg",
                Slot::Mode,
                Some("--yolo"),
                "brain --yolo --bg",
            ),
            (
                "mode switch auto-approve to ask",
                "brain --auto-approve",
                Slot::Mode,
                Some("--ask"),
                "brain --ask",
            ),
            (
                "mode remove yolo",
                "brain --yolo --bg",
                Slot::Mode,
                None,
                "brain --bg",
            ),
            // Place flag slot (`-w`, `--worktree`, `--from-trunk`, `--cwd`).
            (
                "place bare -w to named with from-trunk",
                "brain -w --bg",
                Slot::Place,
                Some("-w palette-m --from-trunk"),
                "brain -w palette-m --from-trunk --bg",
            ),
            (
                "place -w named and from-trunk to cwd",
                "brain -w palette-m --from-trunk --bg",
                Slot::Place,
                Some("--cwd '/tmp/my dir'"),
                "brain --cwd '/tmp/my dir' --bg",
            ),
            (
                "place separated from-trunk and -w replaced once",
                "brain --from-trunk --bg -w feat",
                Slot::Place,
                Some("-w next --from-trunk"),
                "brain -w next --from-trunk --bg",
            ),
            (
                "place separated from-trunk and -w removed",
                "brain --from-trunk --bg -w feat",
                Slot::Place,
                None,
                "brain --bg",
            ),
            (
                "place --worktree=feat to bare -w",
                "brain --worktree=feat --bg",
                Slot::Place,
                Some("-w"),
                "brain -w --bg",
            ),
            (
                "place attached -wfeat remove",
                "brain -wfeat --bg",
                Slot::Place,
                None,
                "brain --bg",
            ),
            (
                "place -w=feat replace",
                "brain -w=feat --bg",
                Slot::Place,
                Some("--cwd /tmp"),
                "brain --cwd /tmp --bg",
            ),
            (
                "place --cwd=/tmp remove",
                "brain --cwd=/tmp --bg",
                Slot::Place,
                None,
                "brain --bg",
            ),
            (
                "place bare -w before positional prompt avoids eating prompt",
                "brain -w feat --from-trunk 'fix auth'",
                Slot::Place,
                Some("-w"),
                "brain --worktree= 'fix auth'",
            ),
            (
                "place bare -w guard is idempotent on --worktree=",
                "brain --worktree= 'fix auth'",
                Slot::Place,
                Some("-w"),
                "brain --worktree= 'fix auth'",
            ),
            (
                "place -w consumes lone hyphen value like clap",
                "brain -w - --bg",
                Slot::Place,
                Some("-w feat"),
                "brain -w feat --bg",
            ),
            (
                "place empty flag string removes slot cleanly",
                "brain -w feat --bg",
                Slot::Place,
                Some(""),
                "brain --bg",
            ),
            (
                "place empty flag string on absent slot is no-op",
                "brain",
                Slot::Place,
                Some("   "),
                "brain",
            ),
            // Placement flag slot (`--new-tab`, `--new-pane`).
            (
                "placement switch new-tab to new-pane",
                "brain --new-tab --bg",
                Slot::Placement,
                Some("--new-pane"),
                "brain --new-pane --bg",
            ),
            (
                "placement remove new-pane",
                "brain --new-pane",
                Slot::Placement,
                None,
                "brain",
            ),
            // Background flag slot (`--bg`).
            (
                "background append",
                "brain --model opus",
                Slot::Background,
                Some("--bg"),
                "brain --model opus --bg",
            ),
            (
                "background remove",
                "brain --bg --model opus",
                Slot::Background,
                None,
                "brain --model opus",
            ),
            // Name value slot (`-n`, `--name`, attached, equals, quoting).
            (
                "name -n replace",
                "brain -n old --bg",
                Slot::Name,
                Some("lead"),
                "brain -n lead --bg",
            ),
            (
                "name --name=old replace with spaces",
                "brain --name=old --bg",
                Slot::Name,
                Some("my agent"),
                "brain -n 'my agent' --bg",
            ),
            (
                "name attached -nold replace with hyphen value",
                "brain -nold --bg",
                Slot::Name,
                Some("-x"),
                "brain --name=-x --bg",
            ),
            (
                "name -n=old remove",
                "brain -n=old --bg",
                Slot::Name,
                None,
                "brain --bg",
            ),
            // Prompt value slot and the filter-word rule (`--model neon fix` vs `brain fix`).
            (
                "positional prompt after filter word replaced in place",
                "brain fix --bg",
                Slot::Prompt,
                Some("fix auth"),
                "brain --prompt 'fix auth' --bg",
            ),
            (
                "quoted positional prompt replaced in place",
                "brain 'fix auth' --bg",
                Slot::Prompt,
                Some("new task"),
                "brain --prompt 'new task' --bg",
            ),
            (
                "filter word alone is never a prompt on set",
                "brain",
                Slot::Prompt,
                Some("fix auth"),
                "brain --prompt 'fix auth'",
            ),
            (
                "filter word alone is never a prompt on remove",
                "brain",
                Slot::Prompt,
                None,
                "brain",
            ),
            (
                "flag-first query treats trailing bare word as positional prompt on set",
                "--model neon fix",
                Slot::Prompt,
                Some("new task"),
                "--model neon --prompt 'new task'",
            ),
            (
                "flag-first query treats trailing bare word as positional prompt on remove",
                "--model neon fix",
                Slot::Prompt,
                None,
                "--model neon",
            ),
            (
                "prompt flag with hyphen value consumed as prompt value",
                "brain --prompt -x --model opus",
                Slot::Prompt,
                Some("hi"),
                "brain --prompt hi --model opus",
            ),
            (
                "prompt flag consumes -- as value, not passthrough separator",
                "brain --prompt -- --model opus",
                Slot::Model,
                Some("neon"),
                "brain --prompt -- --model neon",
            ),
            (
                "prompt flag consumes --model as value, not Model slot",
                "brain --prompt --model",
                Slot::Model,
                Some("neon"),
                "brain --prompt --model --model neon",
            ),
            (
                "prompt equals replace with leading hyphen",
                "brain --prompt=old",
                Slot::Prompt,
                Some("-x is broken"),
                "brain --prompt='-x is broken'",
            ),
            // Optional `rimz agents [launch]` prefix.
            (
                "full prefix replace model",
                "rimz agents launch brain --model opus",
                Slot::Model,
                Some("neon"),
                "rimz agents launch brain --model neon",
            ),
            (
                "short prefix replace positional prompt",
                "rimz agents brain fix",
                Slot::Prompt,
                Some("new"),
                "rimz agents brain --prompt new",
            ),
            (
                "full prefix flag-first keeps first positional as spec",
                "rimz agents launch --model opus fix",
                Slot::Prompt,
                Some("new"),
                "rimz agents launch --model opus fix --prompt new",
            ),
            (
                "full prefix flag-first replaces second positional as prompt",
                "rimz agents launch --model opus brain fix",
                Slot::Prompt,
                Some("new"),
                "rimz agents launch --model opus brain --prompt new",
            ),
            (
                "full prefix remove model leaves prefix intact",
                "rimz agents launch --model opus",
                Slot::Model,
                None,
                "rimz agents launch",
            ),
            (
                "full prefix spec named launch is never a prompt",
                "rimz agents launch launch",
                Slot::Prompt,
                None,
                "rimz agents launch launch",
            ),
            // Pending queries (value pending, open quote, trailing flag prefix).
            (
                "pending value flag replaced in place",
                "brain --model",
                Slot::Model,
                Some("neon"),
                "brain --model neon",
            ),
            (
                "pending value flag removed",
                "brain --model",
                Slot::Model,
                None,
                "brain",
            ),
            (
                "pending value flag kept at tail when appending another slot",
                "brain --model",
                Slot::Effort,
                Some("high"),
                "brain --effort high --model",
            ),
            (
                "pending prompt flag kept at tail so it does not swallow appended flag",
                "brain --prompt",
                Slot::Model,
                Some("neon"),
                "brain --model neon --prompt",
            ),
            (
                "pending equals value flag replaced in place",
                "brain --model=",
                Slot::Model,
                Some("neon"),
                "brain --model neon",
            ),
            (
                "open quote elsewhere preserved on replace",
                "brain --model opus --prompt 'unclosed",
                Slot::Model,
                Some("neon"),
                "brain --model neon --prompt 'unclosed",
            ),
            (
                "open quote kept at tail when appending another slot",
                "brain --prompt 'unclosed",
                Slot::Model,
                Some("neon"),
                "brain --model neon --prompt 'unclosed",
            ),
            (
                "open quote on target slot replaced cleanly",
                "brain --model 'unclosed",
                Slot::Model,
                Some("neon"),
                "brain --model neon",
            ),
            (
                "strict flag prefix preserved when appending",
                "brain --mod",
                Slot::Model,
                Some("neon"),
                "brain --mod --model neon",
            ),
            (
                "lone hyphen is not treated as positional prompt",
                "brain -",
                Slot::Prompt,
                Some("hi"),
                "brain - --prompt hi",
            ),
            (
                "mid-query lone hyphen preserved when setting prompt",
                "brain - --bg",
                Slot::Prompt,
                Some("fix"),
                "brain - --bg --prompt fix",
            ),
            (
                "quoted lone hyphen replaced when setting prompt",
                "brain '-' --bg",
                Slot::Prompt,
                Some("fix"),
                "brain --prompt fix --bg",
            ),
            (
                "quoted lone hyphen removed when clearing prompt",
                "brain '-' --bg",
                Slot::Prompt,
                None,
                "brain --bg",
            ),
            // Erroring queries (unknown flag, conflicts, missing req, trailing backslash, missing
            // val).
            (
                "unknown flag preserved on append",
                "brain --modle neon",
                Slot::Model,
                Some("opus"),
                "brain --modle neon --model opus",
            ),
            (
                "conflicting mode flags collapsed into first position",
                "brain --ask --effort high --yolo",
                Slot::Mode,
                Some("--auto-approve"),
                "brain --auto-approve --effort high",
            ),
            (
                "conflicting fast flags collapsed",
                "brain --fast --no-fast",
                Slot::Fast,
                Some("--fast"),
                "brain --fast",
            ),
            (
                "lonely --from-trunk replaced with full place",
                "brain --from-trunk",
                Slot::Place,
                Some("-w feat --from-trunk"),
                "brain -w feat --from-trunk",
            ),
            (
                "trailing backslash preserved on replace",
                "brain --model opus \\",
                Slot::Model,
                Some("neon"),
                "brain --model neon \\",
            ),
            (
                "standalone trailing backslash preserved on append",
                "brain \\",
                Slot::Model,
                Some("neon"),
                "brain --model neon \\",
            ),
            (
                "standalone trailing backslash is not mistaken for positional prompt",
                "brain \\",
                Slot::Prompt,
                None,
                "brain \\",
            ),
            (
                "missing value before passthrough replaced cleanly",
                "brain --model -- --model opus",
                Slot::Model,
                Some("neon"),
                "brain --model neon -- --model opus",
            ),
            // Duplicates: first replaced in place, rest removed; all removed on None.
            (
                "duplicate model replaced at first and second removed",
                "brain --model opus --effort high --model sonnet",
                Slot::Model,
                Some("neon"),
                "brain --model neon --effort high",
            ),
            (
                "duplicate model all removed",
                "brain --model opus --effort high --model sonnet",
                Slot::Model,
                None,
                "brain --effort high",
            ),
            (
                "positional and flag prompt collapsed at first",
                "brain fix --effort high --prompt hi",
                Slot::Prompt,
                Some("new"),
                "brain --prompt new --effort high",
            ),
            (
                "extra bare words untouched when editing another slot",
                "brain fix the footer",
                Slot::Model,
                Some("neon"),
                "brain fix the footer --model neon",
            ),
            (
                "extra bare words collapsed when setting prompt",
                "brain fix the footer",
                Slot::Prompt,
                Some("fix the footer"),
                "brain --prompt 'fix the footer'",
            ),
            (
                "line continuation before flag preserved on replace",
                "brain \\\n--model opus",
                Slot::Model,
                Some("neon"),
                "brain \\\n--model neon",
            ),
            (
                "line continuation before flag removed cleanly without dangling backslash",
                "brain \\\n--model opus",
                Slot::Model,
                None,
                "brain",
            ),
            (
                "multibyte UTF-8 outside slot preserved verbatim",
                "brain 'café' --model opus",
                Slot::Model,
                Some("neon"),
                "brain 'café' --model neon",
            ),
            // Quoting: brackets, leading hyphen, multiline control chars, empty value.
            (
                "model quoting brackets",
                "brain",
                Slot::Model,
                Some("opus[1m]"),
                "brain --model 'opus[1m]'",
            ),
            (
                "model quoting leading hyphen",
                "brain",
                Slot::Model,
                Some("-x"),
                "brain --model=-x",
            ),
            (
                "prompt quoting multiline and apostrophe",
                "brain",
                Slot::Prompt,
                Some("it's\nmultiline"),
                "brain --prompt $'it\\'s\\nmultiline'",
            ),
            (
                "prompt quoting empty value",
                "brain",
                Slot::Prompt,
                Some(""),
                "brain --prompt ''",
            ),
            // Unmodelled flags taking values are not mistaken for positional prompt, while
            // require_equals flags like `--report` do not consume the following positional prompt.
            (
                "unmodelled value flags skipped and prompt after --report replaced",
                "brain --budget 5.123 --description 'check #1' --report fix",
                Slot::Prompt,
                Some("new"),
                "brain --budget 5.123 --description 'check #1' --report --prompt new",
            ),
            (
                "global flag value is not mistaken for positional prompt",
                "brain --root /other",
                Slot::Prompt,
                None,
                "brain --root /other",
            ),
            // Removing tokens between a bare `-w`/`--worktree` and a value-shaped word guards the
            // worktree flag with `--worktree=` so clap does not rebind the neighbour as its name.
            (
                "remove fast between bare -w and prompt guards worktree",
                "brain -w --fast fix",
                Slot::Fast,
                None,
                "brain --worktree= fix",
            ),
            (
                "remove fast between bare --worktree and prompt guards worktree",
                "brain --worktree --fast fix",
                Slot::Fast,
                None,
                "brain --worktree= fix",
            ),
            (
                "empty flag-slot value between bare -w and prompt guards worktree",
                "brain -w --fast fix",
                Slot::Fast,
                Some(""),
                "brain --worktree= fix",
            ),
            (
                "remove model between bare -w and prompt guards worktree",
                "brain -w --model opus fix",
                Slot::Model,
                None,
                "brain --worktree= fix",
            ),
            (
                "remove tier between bare -w and prompt guards worktree",
                "brain -w --tier senior fix",
                Slot::Tier,
                None,
                "brain --worktree= fix",
            ),
            (
                "remove harness between bare -w and prompt guards worktree",
                "brain -w --harness claude fix",
                Slot::Harness,
                None,
                "brain --worktree= fix",
            ),
            (
                "remove effort between bare -w and prompt guards worktree",
                "brain -w --effort high fix",
                Slot::Effort,
                None,
                "brain --worktree= fix",
            ),
            (
                "remove mode between bare -w and prompt guards worktree",
                "brain -w --yolo fix",
                Slot::Mode,
                None,
                "brain --worktree= fix",
            ),
            (
                "remove placement between bare -w and prompt guards worktree",
                "brain -w --new-tab fix",
                Slot::Placement,
                None,
                "brain --worktree= fix",
            ),
            (
                "remove background between bare -w and prompt guards worktree",
                "brain -w --bg fix",
                Slot::Background,
                None,
                "brain --worktree= fix",
            ),
            (
                "remove name between bare -w and prompt guards worktree",
                "brain -w -n lead fix",
                Slot::Name,
                None,
                "brain --worktree= fix",
            ),
            (
                "duplicate model removal on replace between bare -w and prompt guards worktree",
                "brain --model opus -w --model sonnet fix",
                Slot::Model,
                Some("neon"),
                "brain --model neon --worktree= fix",
            ),
            (
                "duplicate mode removal on replace between bare --worktree and prompt guards worktree",
                "brain --ask --worktree --yolo fix",
                Slot::Mode,
                Some("--auto-approve"),
                "brain --auto-approve --worktree= fix",
            ),
            (
                "remove fast between bare -w and standalone backslash leaves -w bare",
                "brain -w --fast \\",
                Slot::Fast,
                None,
                "brain -w \\",
            ),
            (
                "remove fast between bare -w and surviving flag leaves -w bare",
                "brain -w --fast --bg fix",
                Slot::Fast,
                None,
                "brain -w --bg fix",
            ),
            (
                "remove fast between named -w and prompt leaves -w untouched",
                "brain -w feat --fast fix",
                Slot::Fast,
                None,
                "brain -w feat fix",
            ),
            (
                "remove fast between bare -w and passthrough leaves -w bare",
                "brain -w --fast -- --verbose",
                Slot::Fast,
                None,
                "brain -w -- --verbose",
            ),
        ];

        let actual: Vec<(&str, String)> = cases
            .iter()
            .map(|(label, query, slot, value, _)| (*label, set_flag(query, *slot, *value)))
            .collect();
        let expected: Vec<(&str, String)> = cases
            .iter()
            .map(|(label, _, _, _, expected)| (*label, (*expected).to_owned()))
            .collect();
        assert_eq!(actual, expected);

        // Pin that the `--worktree=` guard parses back as generated worktree + preserved prompt.
        let guarded = parse_ready(&set_flag(
            "brain -w feat --from-trunk 'fix auth'",
            Slot::Place,
            Some("-w"),
        ));
        let guarded_slots = guarded.slots();
        assert_eq!(
            guarded_slots.place,
            Some(DraftPlace::Worktree {
                name: "",
                from_trunk: false,
            })
        );
        assert_eq!(guarded_slots.prompt, Some("fix auth"));
    }

    #[derive(Clone, Debug)]
    struct PropChunk {
        raw: &'static str,
        slot: Option<Slot>,
    }

    const PROP_CHUNKS: &[PropChunk] = &[
        PropChunk {
            raw: "--model opus",
            slot: Some(Slot::Model),
        },
        PropChunk {
            raw: "--model=sonnet",
            slot: Some(Slot::Model),
        },
        PropChunk {
            raw: "--model 'opus[1m]'",
            slot: Some(Slot::Model),
        },
        PropChunk {
            raw: "--tier senior",
            slot: Some(Slot::Tier),
        },
        PropChunk {
            raw: "--harness claude",
            slot: Some(Slot::Harness),
        },
        PropChunk {
            raw: "--effort high",
            slot: Some(Slot::Effort),
        },
        PropChunk {
            raw: "--effort=low",
            slot: Some(Slot::Effort),
        },
        PropChunk {
            raw: "--fast",
            slot: Some(Slot::Fast),
        },
        PropChunk {
            raw: "--no-fast",
            slot: Some(Slot::Fast),
        },
        PropChunk {
            raw: "--ask",
            slot: Some(Slot::Mode),
        },
        PropChunk {
            raw: "--auto-approve",
            slot: Some(Slot::Mode),
        },
        PropChunk {
            raw: "--yolo",
            slot: Some(Slot::Mode),
        },
        PropChunk {
            raw: "-w",
            slot: Some(Slot::Place),
        },
        PropChunk {
            raw: "-w feat",
            slot: Some(Slot::Place),
        },
        PropChunk {
            raw: "--worktree=alt",
            slot: Some(Slot::Place),
        },
        PropChunk {
            raw: "--from-trunk",
            slot: Some(Slot::Place),
        },
        PropChunk {
            raw: "--cwd '/tmp/my dir'",
            slot: Some(Slot::Place),
        },
        PropChunk {
            raw: "--new-tab",
            slot: Some(Slot::Placement),
        },
        PropChunk {
            raw: "--new-pane",
            slot: Some(Slot::Placement),
        },
        PropChunk {
            raw: "--bg",
            slot: Some(Slot::Background),
        },
        PropChunk {
            raw: "-n lead",
            slot: Some(Slot::Name),
        },
        PropChunk {
            raw: "--name=scout",
            slot: Some(Slot::Name),
        },
        PropChunk {
            raw: "--prompt 'fix auth'",
            slot: Some(Slot::Prompt),
        },
        PropChunk {
            raw: "--prompt=-x",
            slot: Some(Slot::Prompt),
        },
        PropChunk {
            raw: "'hello world'",
            slot: Some(Slot::Prompt),
        },
        PropChunk {
            raw: "--budget 5.123",
            slot: None,
        },
        PropChunk {
            raw: "--existing",
            slot: Some(Slot::Existing),
        },
        PropChunk {
            raw: "--description 'check #1'",
            slot: None,
        },
        PropChunk {
            raw: "--report",
            slot: None,
        },
        PropChunk {
            raw: "--modle",
            slot: None,
        },
    ];

    fn arb_slot_and_value() -> impl Strategy<Value = (Slot, Option<&'static str>)> {
        prop_oneof![
            Just((Slot::Model, None)),
            Just((Slot::Model, Some("neon"))),
            Just((Slot::Model, Some("opus[1m]"))),
            Just((Slot::Model, Some("-x"))),
            Just((Slot::Tier, None)),
            Just((Slot::Tier, Some("senior"))),
            Just((Slot::Harness, None)),
            Just((Slot::Harness, Some("claude"))),
            Just((Slot::Harness, Some("agy"))),
            Just((Slot::Effort, None)),
            Just((Slot::Effort, Some("high"))),
            Just((Slot::Effort, Some("-y"))),
            Just((Slot::Fast, None)),
            Just((Slot::Fast, Some("--fast"))),
            Just((Slot::Fast, Some("--no-fast"))),
            Just((Slot::Mode, None)),
            Just((Slot::Mode, Some("--ask"))),
            Just((Slot::Mode, Some("--auto-approve"))),
            Just((Slot::Mode, Some("--yolo"))),
            Just((Slot::Place, None)),
            Just((Slot::Place, Some("-w"))),
            Just((Slot::Place, Some("-w palette-m --from-trunk"))),
            Just((Slot::Place, Some("--cwd '/tmp/my dir'"))),
            Just((Slot::Placement, None)),
            Just((Slot::Placement, Some("--new-tab"))),
            Just((Slot::Placement, Some("--new-pane"))),
            Just((Slot::Background, None)),
            Just((Slot::Background, Some("--bg"))),
            Just((Slot::Existing, None)),
            Just((Slot::Existing, Some("--existing"))),
            Just((Slot::Name, None)),
            Just((Slot::Name, Some("lead"))),
            Just((Slot::Name, Some("my agent"))),
            Just((Slot::Name, Some("-x"))),
            Just((Slot::Prompt, None)),
            Just((Slot::Prompt, Some("fix auth"))),
            Just((Slot::Prompt, Some("-x is broken"))),
            Just((Slot::Prompt, Some("line1\nline2"))),
        ]
    }

    fn find_bounded(haystack: &str, from: usize, unit: &str) -> Option<(usize, usize)> {
        let mut offset = from;
        while let Some(rel) = haystack[offset..].find(unit) {
            let start = offset + rel;
            let end = start + unit.len();
            let left_ok = start == 0 || haystack[..start].ends_with(char::is_whitespace);
            let right_ok =
                end == haystack.len() || haystack[end..].starts_with(char::is_whitespace);
            if left_ok && right_ok {
                return Some((start, end));
            }
            offset = start + 1;
            while offset < haystack.len() && !haystack.is_char_boundary(offset) {
                offset += 1;
            }
        }
        None
    }

    fn expected_only_slot(slot: Slot, value: &str) -> OwnedSlots {
        let mut expected = OwnedSlots::brainstormer();
        match (slot, value) {
            (Slot::Model, v) => expected.model = Some(v.to_owned()),
            (Slot::Tier, "senior") => expected.tier = Some(ModelTier::Senior),
            (Slot::Harness, raw) => expected.harness = Some(resolve_harness(raw).unwrap()),
            (Slot::Effort, v) => expected.effort = Some(v.to_owned()),
            (Slot::Fast, "--fast") => expected.fast = Some(true),
            (Slot::Fast, "--no-fast") => expected.fast = Some(false),
            (Slot::Mode, "--ask") => expected.mode = Some(PermissionMode::Ask),
            (Slot::Mode, "--auto-approve") => expected.mode = Some(PermissionMode::AutoApprove),
            (Slot::Mode, "--yolo") => expected.mode = Some(PermissionMode::Yolo),
            (Slot::Place, "-w") => {
                expected.place = Some(OwnedPlace::Worktree {
                    name: String::new(),
                    from_trunk: false,
                });
            }
            (Slot::Place, "-w palette-m --from-trunk") => {
                expected.place = Some(OwnedPlace::Worktree {
                    name: "palette-m".to_owned(),
                    from_trunk: true,
                });
            }
            (Slot::Place, "--cwd '/tmp/my dir'") => {
                expected.place = Some(OwnedPlace::Cwd(PathBuf::from("/tmp/my dir")));
            }
            (Slot::Placement, "--new-tab") => expected.placement = Some(Placement::NewTab),
            (Slot::Placement, "--new-pane") => expected.placement = Some(Placement::NewPane),
            (Slot::Background, "--bg") => expected.bg = true,
            (Slot::Existing, "--existing") => expected.existing = true,
            (Slot::Name, v) => expected.name = Some(v.to_owned()),
            (Slot::Prompt, v) => expected.prompt = Some(v.to_owned()),
            other => panic!("unexpected (slot, value) in test generator: {other:?}"),
        }
        expected
    }

    fn assert_slot_reads_back(slots: DraftSlots<'_>, slot: Slot, value: Option<&str>) {
        let actual = OwnedSlots::from_borrowed(slots);
        let expected = value.map_or_else(OwnedSlots::brainstormer, |v| expected_only_slot(slot, v));
        match slot {
            Slot::Model => assert_eq!(actual.model, expected.model),
            Slot::Tier => assert_eq!(actual.tier, expected.tier),
            Slot::Harness => assert_eq!(actual.harness, expected.harness),
            Slot::Effort => assert_eq!(actual.effort, expected.effort),
            Slot::Fast => assert_eq!(actual.fast, expected.fast),
            Slot::Mode => assert_eq!(actual.mode, expected.mode),
            Slot::Place => assert_eq!(actual.place, expected.place),
            Slot::Placement => assert_eq!(actual.placement, expected.placement),
            Slot::Background => assert_eq!(actual.bg, expected.bg),
            Slot::Existing => assert_eq!(actual.existing, expected.existing),
            Slot::Name => assert_eq!(actual.name, expected.name),
            Slot::Prompt => assert_eq!(actual.prompt, expected.prompt),
        }
    }

    proptest! {
        #[test]
        fn set_flag_preserves_outside_bytes_is_idempotent_and_round_trips_slots(
            lead_ws in prop_oneof![Just(""), Just(" "), Just("  ")],
            prefix in prop_oneof![Just(None), Just(Some("rimz agents")), Just(Some("rimz agents launch"))],
            spec in prop_oneof![Just(None), Just(Some("brainstormer")), Just(Some("lead"))],
            body_indices in proptest::collection::vec(0..PROP_CHUNKS.len(), 0..=7),
            seps in proptest::collection::vec(prop_oneof![Just(" "), Just("  "), Just("\t")], 10..=12),
            passthrough in prop_oneof![
                Just(None),
                Just(Some("-- --model decoy --bg 'two words'")),
                Just(Some("-- -v")),
            ],
            trail_ws in prop_oneof![Just(""), Just(" ")],
            (slot, value) in arb_slot_and_value(),
        ) {
            // Assemble ground-truth tokens so every chunk has an unambiguous role in the query:
            // - no positional chunk when spec is absent and either a prefix is present (clap reads
            //   the first positional anywhere as the spec) or the chunk would be token 0 (the
            //   filter word),
            // - no positional chunk immediately after bare `-w` (clap would read it as `-w`'s
            //   name).
            let mut units: Vec<(Option<Slot>, &'static str)> = Vec::new();
            if let Some(p) = prefix {
                units.push((None, p));
            }
            if let Some(s) = spec {
                units.push((None, s));
            }
            let mut prev_bare_worktree = false;
            for idx in body_indices {
                let chunk = &PROP_CHUNKS[idx];
                let is_positional = !chunk.raw.starts_with('-');
                if is_positional && spec.is_none() && (prefix.is_some() || units.is_empty()) {
                    continue;
                }
                if is_positional && prev_bare_worktree {
                    continue;
                }
                units.push((chunk.slot, chunk.raw));
                prev_bare_worktree = chunk.raw == "-w";
            }
            if let Some(pt) = passthrough {
                units.push((None, pt));
            }

            let mut query = String::from(lead_ws);
            for (i, (_, raw)) in units.iter().enumerate() {
                if i > 0 {
                    query.push_str(seps[i % seps.len()]);
                }
                query.push_str(raw);
            }
            query.push_str(trail_ws);

            let actual = set_flag(&query, slot, value);

            // 1. Every unit outside `slot` appears byte for byte and in order in `actual` (a bare
            // `-w` may be spelled `--worktree=` when a cut makes it adjacent to a value-shaped
            // word).
            let non_slot_units: Vec<&str> = units
                .iter()
                .filter_map(|(unit_slot, raw)| (*unit_slot != Some(slot)).then_some(*raw))
                .collect();
            let mut gaps: Vec<&str> = Vec::with_capacity(non_slot_units.len() + 1);
            let mut gap_cursor = 0;
            for &unit in &non_slot_units {
                let found = match (
                    find_bounded(&actual, gap_cursor, unit),
                    (unit == "-w")
                        .then(|| find_bounded(&actual, gap_cursor, "--worktree="))
                        .flatten(),
                ) {
                    (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
                    (a, b) => a.or(b),
                };
                let Some((start, end)) = found else {
                    prop_assert!(
                        false,
                        "non-slot unit {:?} missing or unseparated after offset {} in actual={:?} (query={:?} slot={:?} value={:?})",
                        unit,
                        gap_cursor,
                        actual,
                        query,
                        slot,
                        value
                    );
                    unreachable!();
                };
                gaps.push(&actual[gap_cursor..start]);
                gap_cursor = end;
            }
            gaps.push(&actual[gap_cursor..]);

            prop_assert!(
                actual.starts_with(lead_ws),
                "leading whitespace altered: query={:?} actual={:?} slot={:?} value={:?}",
                query,
                actual,
                slot,
                value
            );
            if !units.is_empty() {
                prop_assert!(
                    actual.ends_with(trail_ws),
                    "trailing whitespace altered: query={:?} actual={:?} slot={:?} value={:?}",
                    query,
                    actual,
                    slot,
                    value
                );
            }

            // 2. What lies between non-slot units is whitespace or the slot's own rendered tokens.
            let first_slot_unit = units
                .iter()
                .position(|(unit_slot, _)| *unit_slot == Some(slot));
            let non_ws_gaps: Vec<(usize, &str)> = gaps
                .iter()
                .enumerate()
                .filter(|(_, gap)| !gap.trim().is_empty())
                .map(|(idx, gap)| (idx, *gap))
                .collect();
            let inserted_gap_idx = match value {
                None => {
                    prop_assert!(
                        non_ws_gaps.is_empty(),
                        "unexpected non-whitespace left after removing {:?}: gaps={:?} query={:?} actual={:?}",
                        slot,
                        non_ws_gaps,
                        query,
                        actual
                    );
                    None
                }
                Some(val) => {
                    prop_assert_eq!(
                        non_ws_gaps.len(),
                        1,
                        "expected one gap carrying rendered {:?} tokens, got {:?} (query={:?} value={:?} actual={:?})",
                        slot,
                        non_ws_gaps,
                        query,
                        value,
                        actual
                    );
                    let (slot_gap_idx, slot_gap) = non_ws_gaps[0];
                    let expected_gap_idx = match first_slot_unit {
                        Some(first_idx) => units[..first_idx]
                            .iter()
                            .filter(|(unit_slot, _)| *unit_slot != Some(slot))
                            .count(),
                        None => non_slot_units.len() - usize::from(passthrough.is_some()),
                    };
                    prop_assert_eq!(
                        slot_gap_idx,
                        expected_gap_idx,
                        "rendered {:?} landed in gap {}, expected {} (query={:?} value={:?} actual={:?})",
                        slot,
                        slot_gap_idx,
                        expected_gap_idx,
                        query,
                        value,
                        actual
                    );
                    let rendered = slot_gap.trim();
                    let DraftParse::Ready(slot_draft) =
                        LaunchDraft::parse(&format!("brainstormer {rendered}"))
                    else {
                        prop_assert!(
                            false,
                            "rendered {:?} tokens {:?} failed to parse (query={:?} value={:?} actual={:?})",
                            slot,
                            rendered,
                            query,
                            value,
                            actual
                        );
                        unreachable!();
                    };
                    prop_assert_eq!(
                        OwnedSlots::from_borrowed(slot_draft.slots()),
                        expected_only_slot(slot, val),
                        "rendered {:?} tokens {:?} carried unexpected slots (query={:?} value={:?} actual={:?})",
                        slot,
                        rendered,
                        query,
                        value,
                        actual
                    );
                    prop_assert!(
                        slot_draft.args.overrides.passthrough.is_empty(),
                        "rendered {:?} tokens {:?} carried passthrough tokens (query={:?} value={:?} actual={:?})",
                        slot,
                        rendered,
                        query,
                        value,
                        actual
                    );
                    Some(slot_gap_idx)
                }
            };

            // Untouched separators between consecutive non-slot units stay byte-for-byte identical.
            let mut non_slot_seen = usize::from(
                units
                    .first()
                    .is_some_and(|(unit_slot, _)| *unit_slot != Some(slot)),
            );
            for i in 1..units.len() {
                if units[i - 1].0 != Some(slot)
                    && units[i].0 != Some(slot)
                    && inserted_gap_idx != Some(non_slot_seen)
                {
                    prop_assert_eq!(
                        gaps[non_slot_seen],
                        seps[i % seps.len()],
                        "separator between untouched non-slot units changed at gap {} (query={:?} slot={:?} value={:?} actual={:?})",
                        non_slot_seen,
                        query,
                        slot,
                        value,
                        actual
                    );
                }
                if units[i].0 != Some(slot) {
                    non_slot_seen += 1;
                }
            }

            // 3. When the query had no token of `slot`, remove is a no-op and set then remove
            // returns the query byte for byte.
            if first_slot_unit.is_none() {
                match value {
                    None => prop_assert_eq!(
                        &actual,
                        &query,
                        "removing absent {:?} changed query={:?} to actual={:?}",
                        slot,
                        query,
                        actual
                    ),
                    Some(_) => {
                        let restored = set_flag(&actual, slot, None);
                        prop_assert_eq!(
                            &restored,
                            &query,
                            "set then remove did not restore query={:?} for slot={:?} value={:?} (after set: actual={:?})",
                            query,
                            slot,
                            value,
                            actual
                        );
                    }
                }
            }

            // 4. Idempotence.
            let twice = set_flag(&actual, slot, value);
            prop_assert_eq!(
                &twice,
                &actual,
                "not idempotent for query={:?} slot={:?} value={:?}",
                query,
                slot,
                value
            );

            // 5. Where a draft parses before and after, `slots()` reads back the value set.
            if let (DraftParse::Ready(_), DraftParse::Ready(after)) =
                (LaunchDraft::parse(&query), LaunchDraft::parse(&actual))
            {
                assert_slot_reads_back(after.slots(), slot, value);
            }
        }
    }

    fn clear_slot(slots: &mut OwnedSlots, slot: Slot) {
        match slot {
            Slot::Model => slots.model = None,
            Slot::Tier => slots.tier = None,
            Slot::Harness => slots.harness = None,
            Slot::Effort => slots.effort = None,
            Slot::Fast => slots.fast = None,
            Slot::Mode => slots.mode = None,
            Slot::Place => slots.place = None,
            Slot::Placement => slots.placement = None,
            Slot::Background => slots.bg = false,
            Slot::Existing => slots.existing = false,
            Slot::Name => slots.name = None,
            Slot::Prompt => slots.prompt = None,
        }
    }

    fn arb_ready_query_tokens() -> impl Strategy<Value = Vec<&'static str>> {
        (
            prop_oneof![
                Just(None),
                Just(Some("--model opus")),
                Just(Some("--tier senior")),
            ],
            prop_oneof![Just(None), Just(Some("--harness claude"))],
            prop_oneof![Just(None), Just(Some("--effort high"))],
            prop_oneof![Just(None), Just(Some("--fast")), Just(Some("--no-fast"))],
            prop_oneof![
                Just(None),
                Just(Some("--ask")),
                Just(Some("--auto-approve")),
                Just(Some("--yolo")),
            ],
            prop_oneof![
                Just(None),
                Just(Some("-w")),
                Just(Some("--worktree")),
                Just(Some("-w feat")),
                Just(Some("--cwd '/tmp/my dir'")),
            ],
            prop_oneof![
                Just(None),
                Just(Some("--new-tab")),
                Just(Some("--new-pane")),
            ],
            prop_oneof![Just(None), Just(Some("--bg"))],
            prop_oneof![Just(None), Just(Some("-n lead"))],
            prop_oneof![
                Just(None),
                Just(Some("fix")),
                Just(Some("'fix auth'")),
                Just(Some("--prompt 'fix auth'")),
            ],
            prop_oneof![
                Just(None),
                Just(Some("--budget 5.123")),
                Just(Some("--report")),
            ],
        )
            .prop_flat_map(
                |(
                    model_or_tier,
                    harness,
                    effort,
                    fast,
                    mode,
                    place,
                    placement,
                    bg,
                    name,
                    prompt,
                    extra,
                )| {
                    let tokens: Vec<&'static str> = [
                        model_or_tier,
                        harness,
                        effort,
                        fast,
                        mode,
                        place,
                        placement,
                        bg,
                        name,
                        prompt,
                        extra,
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    Just(tokens).prop_shuffle()
                },
            )
    }

    fn arb_edit_slot_and_value() -> impl Strategy<Value = (Slot, Option<&'static str>)> {
        prop_oneof![
            4 => arb_slot_and_value(),
            1 => Just((Slot::Fast, Some(""))),
            1 => Just((Slot::Mode, Some("   "))),
            1 => Just((Slot::Place, Some(""))),
            1 => Just((Slot::Placement, Some(""))),
            1 => Just((Slot::Background, Some(""))),
            1 => Just((Slot::Existing, Some(""))),
        ]
    }

    proptest! {
        #[test]
        fn set_flag_leaves_every_other_slot_unchanged(
            tokens in arb_ready_query_tokens(),
            passthrough in prop_oneof![Just(None), Just(Some("-- --verbose"))],
            (slot, value) in arb_edit_slot_and_value(),
        ) {
            let mut parts = vec!["brainstormer"];
            parts.extend(tokens);
            if let Some(pt) = passthrough {
                parts.push(pt);
            }
            let query = parts.join(" ");
            let edited = set_flag(&query, slot, value);

            if let (DraftParse::Ready(before), DraftParse::Ready(after)) =
                (LaunchDraft::parse(&query), LaunchDraft::parse(&edited))
            {
                let mut before_other = OwnedSlots::from_borrowed(before.slots());
                let mut after_other = OwnedSlots::from_borrowed(after.slots());
                clear_slot(&mut before_other, slot);
                clear_slot(&mut after_other, slot);
                prop_assert_eq!(
                    after_other,
                    before_other,
                    "edit changed a slot other than {:?}: query={:?} value={:?} edited={:?}",
                    slot,
                    query,
                    value,
                    edited
                );
                prop_assert_eq!(
                    &after.args.overrides.passthrough,
                    &before.args.overrides.passthrough,
                    "edit changed passthrough: query={:?} slot={:?} value={:?} edited={:?}",
                    query,
                    slot,
                    value,
                    edited
                );
                let effective_value = value.filter(|raw| {
                    !matches!(
                        slot,
                        Slot::Fast
                            | Slot::Mode
                            | Slot::Place
                            | Slot::Placement
                            | Slot::Background
                            | Slot::Existing
                    ) || !raw.trim().is_empty()
                });
                assert_slot_reads_back(after.slots(), slot, effective_value);
            }
        }

        #[test]
        fn set_flag_value_slots_round_trip_arbitrary_strings(
            slot in prop_oneof![
                Just(Slot::Model),
                Just(Slot::Effort),
                Just(Slot::Name),
                Just(Slot::Prompt),
            ],
            value in proptest::string::string_regex("[\\x00-\\x1f\\x7fa-zA-Z0-9 _'\"\\\\$#~\\[\\]\\-=:./é]{0,24}")
                .unwrap(),
        ) {
            let query = "brainstormer  --budget 5.123  --bg  -- --model decoy";
            let edited = set_flag(query, slot, Some(&value));
            prop_assert!(
                edited.starts_with("brainstormer  --budget 5.123  --bg "),
                "prefix changed: edited={edited:?}"
            );
            prop_assert!(
                edited.ends_with("  -- --model decoy"),
                "passthrough changed: edited={edited:?}"
            );
            prop_assert_eq!(set_flag(&edited, slot, Some(&value)), edited.clone());
            if value.contains('\0') {
                prop_assert!(
                    matches!(LaunchDraft::parse(&edited), DraftParse::Error(_)),
                    "NUL value must fail to parse: edited={edited:?}"
                );
            } else {
                let DraftParse::Ready(draft) = LaunchDraft::parse(&edited) else {
                    prop_assert!(false, "edited query failed to parse: edited={:?}", edited);
                    unreachable!();
                };
                let slots = draft.slots();
                match slot {
                    Slot::Model => prop_assert_eq!(slots.model, Some(value.as_str())),
                    Slot::Effort => prop_assert_eq!(slots.effort, Some(value.as_str())),
                    Slot::Name => prop_assert_eq!(slots.name, Some(value.as_str())),
                    Slot::Prompt => prop_assert_eq!(slots.prompt, Some(value.as_str())),
                    _ => unreachable!(),
                }
            }
            prop_assert_eq!(set_flag(&edited, slot, None), query);
        }
    }
}

mod team_draft {
    use super::preview::PreviewFixture;
    use super::*;

    #[track_caller]
    fn parse_team_ready(query: &str) -> TeamDraft {
        match TeamDraft::parse(query) {
            TeamDraftParse::Ready(draft) => draft,
            other => panic!("expected Ready for `{query}`, got {other:?}"),
        }
    }

    #[track_caller]
    fn parse_team_error(query: &str) -> String {
        match TeamDraft::parse(query) {
            TeamDraftParse::Error(message) => {
                assert!(
                    !message.chars().any(char::is_control),
                    "error for `{query}` must be one line with no raw control characters, got: {message:?}"
                );
                assert!(
                    !message.contains('✗'),
                    "error for `{query}` must carry no glyph, got: {message:?}"
                );
                message
            }
            other => panic!("expected Error for `{query}`, got {other:?}"),
        }
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct OwnedTeamSlots {
        team: String,
        lane: Option<String>,
        place: Option<String>,
        bg: bool,
        existing: bool,
        prompt: Option<String>,
        extras: Vec<String>,
    }

    impl OwnedTeamSlots {
        fn from_borrowed(slots: TeamDraftSlots<'_>) -> Self {
            Self {
                team: slots.team.to_owned(),
                lane: slots.lane.map(str::to_owned),
                place: slots.place.map(str::to_owned),
                bg: slots.bg,
                existing: slots.existing,
                prompt: slots.prompt.map(str::to_owned),
                extras: slots.extras.to_vec(),
            }
        }
    }

    #[test]
    fn parse_pending_states_cover_quotes_trailing_values_and_strict_flag_prefixes() {
        let cases: &[(&str, Pending)] = &[
            ("forge 'unclosed", Pending::Quote),
            ("forge \"unclosed", Pending::Quote),
            ("forge $'unclosed", Pending::Quote),
            ("forge --budget", Pending::Value("--budget".to_owned())),
            ("forge --timeout", Pending::Value("--timeout".to_owned())),
            (
                "forge --isolation",
                Pending::Value("--isolation".to_owned()),
            ),
            (
                "forge --description",
                Pending::Value("--description".to_owned()),
            ),
            ("forge --channel", Pending::Value("--channel".to_owned())),
            ("forge --report=", Pending::Value("--report=".to_owned())),
            (
                "rimz teams launch forge --budget",
                Pending::Value("--budget".to_owned()),
            ),
            ("forge -", Pending::Flag("-".to_owned())),
            ("forge --", Pending::Flag("--".to_owned())),
            ("forge --b", Pending::Flag("--b".to_owned())),
            ("forge --bu", Pending::Flag("--bu".to_owned())),
            ("forge --iso", Pending::Flag("--iso".to_owned())),
            ("forge --ch", Pending::Flag("--ch".to_owned())),
            ("forge --ex", Pending::Flag("--ex".to_owned())),
            ("forge --bg --bu", Pending::Flag("--bu".to_owned())),
            ("forge 'fix' -", Pending::Flag("-".to_owned())),
            ("forge '-' -", Pending::Flag("-".to_owned())),
            ("forge -w --bu", Pending::Flag("--bu".to_owned())),
            ("rimz teams --b", Pending::Flag("--b".to_owned())),
            (
                "rimz teams launch forge --iso",
                Pending::Flag("--iso".to_owned()),
            ),
        ];

        for &(query, ref expected) in cases {
            assert_eq!(
                TeamDraft::parse(query),
                TeamDraftParse::Pending(expected.clone()),
                "query={query:?}"
            );
        }
    }

    #[test]
    fn parse_refuses_globals_continue_retired_lex_errors_and_bad_targets() {
        for (query, expected) in [
            ("forge\\", "trailing backslash"),
            ("forge\0", "NUL byte is not allowed"),
            ("forge $'a\\x00b'", "NUL byte is not allowed"),
            ("forge - --bg", "- is not a launch flag"),
            (
                "forge --mux zellij",
                "--mux cannot run from the palette; run it in a shell",
            ),
            (
                "forge --zellij",
                "--zellij cannot run from the palette; run it in a shell",
            ),
            (
                "forge --tmux",
                "--tmux cannot run from the palette; run it in a shell",
            ),
            (
                "forge --root /other",
                "--root cannot run from the palette; run it in a shell",
            ),
            (
                "forge --color never",
                "--color cannot run from the palette; run it in a shell",
            ),
            (
                "forge --continue",
                "--continue cannot run from the palette; run it in a shell",
            ),
            ("forge -h", "-h is not a launch flag"),
            ("forge --help", "--help is not a launch flag"),
            (
                "forge fix auth",
                "quote a prompt of several words, or press ⇧⇥",
            ),
            (
                "forge#",
                "expected a worktree or lane after `#` in `forge#`",
            ),
            (
                "forge#feat -w other",
                "worktree given twice; use either `team#worktree` or `-w/--worktree`",
            ),
            (
                "forge#feat --channel main",
                "--channel cannot be used with team#worktree addressing",
            ),
        ] {
            assert_eq!(parse_team_error(query), expected, "query={query:?}");
        }

        for query in ["", "   ", "rimz teams", "rimz teams launch", "#feat", "''"] {
            let err = parse_team_error(query);
            assert!(!err.is_empty(), "query={query:?}");
        }

        let resume_err = parse_team_error("forge --resume");
        assert!(
            resume_err.contains("--continue") && !resume_err.contains("is per agent"),
            "retired --resume must keep clap's retirement suggestion: {resume_err:?}"
        );
        let from_pr_err = parse_team_error("forge --from-pr=42");
        assert!(
            from_pr_err.contains("worktree new"),
            "retired --from-pr must keep retirement suggestion: {from_pr_err:?}"
        );

        let typo_err = parse_team_error("forge --budgt 5");
        assert!(
            typo_err.contains("--budgt is not a launch flag") && typo_err.contains("--budget"),
            "typo should suggest --budget: {typo_err:?}"
        );

        let prefix_of_agent_flag = parse_team_error("forge --mod");
        assert_eq!(prefix_of_agent_flag, "--mod is not a launch flag");

        let conflict = parse_team_error("forge -w feat --channel main");
        assert!(
            conflict.contains("conflict"),
            "expected conflict error: {conflict:?}"
        );

        let bad_iso = parse_team_error("forge --isolation bogus");
        assert!(
            bad_iso.contains("--isolation") && bad_iso.contains("bogus"),
            "expected invalid value error: {bad_iso:?}"
        );

        let empty_budget = parse_team_error("forge --budget=");
        assert!(
            empty_budget.contains("--budget") && empty_budget.contains("empty"),
            "expected empty budget validation error: {empty_budget:?}"
        );
    }

    #[test]
    fn parse_refuses_per_agent_flags_with_team_wording_derived_from_clap() {
        let cases: &[(&str, &str)] = &[
            (
                "forge --model neon",
                "--model is per agent; forge's seats keep their own models",
            ),
            (
                "forge --model=neon",
                "--model is per agent; forge's seats keep their own models",
            ),
            (
                "forge --model",
                "--model is per agent; forge's seats keep their own models",
            ),
            (
                "forge#feat --model neon",
                "--model is per agent; forge's seats keep their own models",
            ),
            (
                "rimz teams launch forge --effort high",
                "--effort is per agent; forge's seats keep their own efforts",
            ),
            (
                "forge --fast",
                "--fast is per agent; forge's seats keep their own fast settings",
            ),
            (
                "forge --no-fast",
                "--no-fast is per agent; forge's seats keep their own fast settings",
            ),
            (
                "forge --ask",
                "--ask is per agent; forge's seats keep their own modes",
            ),
            (
                "forge --auto-approve",
                "--auto-approve is per agent; forge's seats keep their own modes",
            ),
            (
                "forge --yolo",
                "--yolo is per agent; forge's seats keep their own modes",
            ),
            (
                "forge -n lead",
                "-n is per agent; forge's seats keep their own names",
            ),
            (
                "forge --name lead",
                "--name is per agent; forge's seats keep their own names",
            ),
            (
                "forge --new-pane",
                "--new-pane is per agent; forge's seats keep their own panes",
            ),
            (
                "forge --tier senior",
                "--tier is per agent; forge's seats keep their own tiers",
            ),
            (
                "forge --harness claude",
                "--harness is per agent; forge's seats keep their own harnesses",
            ),
            (
                "--bg forge --model neon",
                "--model is per agent; forge's seats keep their own models",
            ),
            (
                "--model neon forge",
                "--model is per agent; forge's seats keep their own models",
            ),
            (
                "forge --prompt hi",
                "--prompt is not a team flag; put the leader's prompt after `forge`",
            ),
            (
                "forge --prompt=hi",
                "--prompt is not a team flag; put the leader's prompt after `forge`",
            ),
        ];

        for &(query, expected) in cases {
            assert_eq!(parse_team_error(query), expected, "query={query:?}");
        }

        let no_team = parse_team_error("--model neon");
        assert!(
            no_team.starts_with("--model is per agent;") && no_team.contains("models"),
            "no-team per-agent refusal: {no_team:?}"
        );
        let no_team_prompt = parse_team_error("--prompt hi");
        assert_eq!(
            no_team_prompt,
            "--prompt is not a team flag; put the leader's prompt after the team name"
        );

        let mut cli = <crate::cli::Cli as CommandFactory>::command();
        cli.build();
        let agent_cmd = cli
            .find_subcommand("agents")
            .and_then(|agents| agents.find_subcommand("launch"))
            .expect("Cli defines `agents launch`");
        let team_cmd = cli
            .find_subcommand("teams")
            .and_then(|teams| teams.find_subcommand("launch"))
            .expect("Cli defines `teams launch`");

        let mut checked = 0usize;
        for arg in agent_cmd.get_arguments() {
            if !is_launch_flag_arg(arg) || arg.is_global_set() {
                continue;
            }
            let flag = match arg.get_long() {
                Some(long) => format!("--{long}"),
                None => match arg.get_short() {
                    Some(short) => format!("-{short}"),
                    None => continue,
                },
            };
            if find_arg_by_flag(team_cmd, &flag).is_some() {
                continue;
            }
            let err = parse_team_error(&format!("forge {flag}"));
            if flag == "--prompt" {
                assert_eq!(
                    err,
                    "--prompt is not a team flag; put the leader's prompt after `forge`"
                );
            } else {
                assert!(
                    err.starts_with(&format!(
                        "{flag} is per agent; forge's seats keep their own "
                    )),
                    "every agent-only flag must refuse with per-agent wording: flag={flag} err={err:?}"
                );
            }
            checked += 1;
        }
        assert!(
            checked >= 15,
            "expected at least 15 agent-only launch flags from clap, found {checked}"
        );
    }

    #[test]
    fn slots_argv_and_command_line_round_trip_and_parse_through_real_cli() {
        let cases: Vec<(&str, OwnedTeamSlots, Vec<&str>, &str)> = vec![
            (
                "forge",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    ..OwnedTeamSlots::default()
                },
                vec!["teams", "launch", "forge"],
                "rimz teams launch forge",
            ),
            (
                "rimz teams forge#feat --bg 'fix auth'",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    lane: Some("feat".to_owned()),
                    bg: true,
                    prompt: Some("fix auth".to_owned()),
                    ..OwnedTeamSlots::default()
                },
                vec!["teams", "launch", "forge#feat", "--bg", "fix auth"],
                "rimz teams launch forge#feat --bg 'fix auth'",
            ),
            (
                "rimz teams launch forge 'fix auth' --bg -w palette-m --budget 5 --isolation scoped --timeout 10m --description 'check #1' --report --existing --new-tab",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    place: Some("palette-m".to_owned()),
                    bg: true,
                    existing: true,
                    prompt: Some("fix auth".to_owned()),
                    extras: vec![
                        "--budget".to_owned(),
                        "5".to_owned(),
                        "--isolation".to_owned(),
                        "scoped".to_owned(),
                        "--timeout".to_owned(),
                        "10m".to_owned(),
                        "--description".to_owned(),
                        "check #1".to_owned(),
                        "--report=true".to_owned(),
                        "--new-tab".to_owned(),
                    ],
                    ..OwnedTeamSlots::default()
                },
                vec![
                    "teams",
                    "launch",
                    "forge",
                    "-w",
                    "palette-m",
                    "--existing",
                    "--bg",
                    "--budget",
                    "5",
                    "--isolation",
                    "scoped",
                    "--timeout",
                    "10m",
                    "--description",
                    "check #1",
                    "--report=true",
                    "--new-tab",
                    "fix auth",
                ],
                "rimz teams launch forge -w palette-m --existing --bg --budget 5 --isolation scoped --timeout 10m --description 'check #1' --report=true --new-tab 'fix auth'",
            ),
            (
                "forge -w",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    place: Some(String::new()),
                    ..OwnedTeamSlots::default()
                },
                vec!["teams", "launch", "forge", "-w"],
                "rimz teams launch forge -w",
            ),
            (
                "forge -w -- 'fix auth'",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    place: Some(String::new()),
                    prompt: Some("fix auth".to_owned()),
                    ..OwnedTeamSlots::default()
                },
                vec!["teams", "launch", "forge", "--worktree=", "fix auth"],
                "rimz teams launch forge --worktree='' 'fix auth'",
            ),
            (
                "forge -- '- fix auth'",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    prompt: Some("- fix auth".to_owned()),
                    ..OwnedTeamSlots::default()
                },
                vec!["teams", "launch", "forge", "--", "- fix auth"],
                "rimz teams launch forge -- '- fix auth'",
            ),
            (
                "forge '-' --bg",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    bg: true,
                    prompt: Some("-".to_owned()),
                    ..OwnedTeamSlots::default()
                },
                vec!["teams", "launch", "forge", "--bg", "--", "-"],
                "rimz teams launch forge --bg -- -",
            ),
            (
                "forge ''",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    prompt: Some(String::new()),
                    ..OwnedTeamSlots::default()
                },
                vec!["teams", "launch", "forge", ""],
                "rimz teams launch forge ''",
            ),
            (
                "forge --worktree=-feat",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    place: Some("-feat".to_owned()),
                    ..OwnedTeamSlots::default()
                },
                vec!["teams", "launch", "forge", "--worktree=-feat"],
                "rimz teams launch forge --worktree=-feat",
            ),
            (
                "forge --channel alpha --report=false",
                OwnedTeamSlots {
                    team: "forge".to_owned(),
                    extras: vec![
                        "--channel".to_owned(),
                        "alpha".to_owned(),
                        "--report=false".to_owned(),
                    ],
                    ..OwnedTeamSlots::default()
                },
                vec![
                    "teams",
                    "launch",
                    "forge",
                    "--channel",
                    "alpha",
                    "--report=false",
                ],
                "rimz teams launch forge --channel alpha --report=false",
            ),
        ];

        for (query, expected_slots, expected_argv, expected_line) in cases {
            let draft = parse_team_ready(query);
            assert_eq!(
                OwnedTeamSlots::from_borrowed(draft.slots()),
                expected_slots,
                "slots mismatch for {query:?}"
            );
            assert_eq!(draft.argv(), expected_argv, "argv mismatch for {query:?}");
            assert_eq!(
                draft.command_line(),
                expected_line,
                "command_line mismatch for {query:?}"
            );
            assert_eq!(
                TeamDraft::parse(&draft.command_line()),
                TeamDraftParse::Ready(draft.clone()),
                "round-trip mismatch for {query:?}"
            );
            let cli_argv: Vec<String> = std::iter::once("rimz".to_owned())
                .chain(draft.argv())
                .collect();
            <crate::cli::Cli as clap::Parser>::try_parse_from(&cli_argv)
                .unwrap_or_else(|err| panic!("argv for {query:?} failed real CLI parse: {err}"));
        }
    }

    #[test]
    fn team_modeled_arg_ids_exist_on_real_team_launch_command() {
        let mut cli = <crate::cli::Cli as CommandFactory>::command();
        cli.build();
        let team_cmd = cli
            .find_subcommand("teams")
            .and_then(|teams| teams.find_subcommand("launch"))
            .expect("Cli defines `teams launch`");
        let missing: Vec<&str> = TEAM_MODELED_ARG_IDS
            .iter()
            .copied()
            .filter(|id| !team_cmd.get_arguments().any(|arg| arg.get_id() == *id))
            .collect();
        assert!(
            missing.is_empty(),
            "TEAM_MODELED_ARG_IDS contains ids absent from `rimz teams launch`: {missing:?}"
        );
        let unmapped: Vec<&str> = TEAM_MODELED_ARG_IDS
            .iter()
            .copied()
            .filter(|id| *id != "name" && TeamSlot::from_arg_id(id).is_none())
            .collect();
        assert!(
            unmapped.is_empty(),
            "TEAM_MODELED_ARG_IDS contains slot ids unmapped by TeamSlot::from_arg_id: {unmapped:?}"
        );
    }

    #[test]
    fn parse_reuses_cached_team_command_without_drift() {
        let probes = [
            "forge --bg -w feat --budget 5 'fix auth'",
            "forge --bu",
            "forge --model neon",
            "forge --budget",
            "forge --continue",
            "forge --root /other",
            "forge --help",
            "",
            "forge --resume",
            "forge#feat -w other",
            "forge -- '- fix'",
        ];
        let baseline: Vec<_> = probes.iter().map(|q| TeamDraft::parse(q)).collect();
        assert!(matches!(baseline[0], TeamDraftParse::Ready(_)));
        for _ in 0..5 {
            let repeated: Vec<_> = probes.iter().map(|q| TeamDraft::parse(q)).collect();
            assert_eq!(repeated, baseline);
        }
    }

    #[test]
    fn set_team_flag_edits_place_bg_and_prompt_preserving_outside_bytes() {
        let cases: &[(&str, &str, TeamSlot, Option<&str>, &str)] = &[
            (
                "append place",
                "forge",
                TeamSlot::Place,
                Some("-w feat"),
                "forge -w feat",
            ),
            (
                "replace place keeping surrounding spaces",
                "forge  -w  old   --bg",
                TeamSlot::Place,
                Some("-w feat"),
                "forge  -w feat   --bg",
            ),
            (
                "remove place",
                "forge -w feat --bg",
                TeamSlot::Place,
                None,
                "forge --bg",
            ),
            (
                "remove lane suffix from team token",
                "forge#feat --bg 'fix auth'",
                TeamSlot::Place,
                None,
                "forge --bg 'fix auth'",
            ),
            (
                "replace lane suffix with worktree flag",
                "forge#feat  --bg",
                TeamSlot::Place,
                Some("-w other"),
                "forge  --bg -w other",
            ),
            (
                "replace quoted lane suffix with worktree flag",
                "'forge#feat' --bg",
                TeamSlot::Place,
                Some("-w other"),
                "forge --bg -w other",
            ),
            (
                "prefixed lane suffix strip",
                "rimz teams launch forge#feat --bg",
                TeamSlot::Place,
                Some("-w alpha"),
                "rimz teams launch forge --bg -w alpha",
            ),
            (
                "bare worktree guarded before positional prompt",
                "forge -w old 'fix auth'",
                TeamSlot::Place,
                Some("-w"),
                "forge --worktree= 'fix auth'",
            ),
            (
                "append bg",
                "forge --budget 5",
                TeamSlot::Background,
                Some("--bg"),
                "forge --budget 5 --bg",
            ),
            (
                "remove bg",
                "forge --bg --budget 5",
                TeamSlot::Background,
                None,
                "forge --budget 5",
            ),
            (
                "removing bg between bare -w and prompt guards -w",
                "forge -w --bg 'fix auth'",
                TeamSlot::Background,
                None,
                "forge --worktree= 'fix auth'",
            ),
            (
                "append bg before -- prompt",
                "forge -- '- fix'",
                TeamSlot::Background,
                Some("--bg"),
                "forge --bg -- '- fix'",
            ),
            (
                "append prompt plain",
                "forge --bg",
                TeamSlot::Prompt,
                Some("fix auth"),
                "forge --bg 'fix auth'",
            ),
            (
                "append prompt after bare -w guards -w",
                "forge -w",
                TeamSlot::Prompt,
                Some("go"),
                "forge --worktree= go",
            ),
            (
                "append hyphen prompt uses --",
                "forge --bg",
                TeamSlot::Prompt,
                Some("- fix"),
                "forge --bg -- '- fix'",
            ),
            (
                "replace prompt in place",
                "forge  'old task'   --bg",
                TeamSlot::Prompt,
                Some("new task"),
                "forge  'new task'   --bg",
            ),
            (
                "replace mid-query prompt with hyphen prompt moves after flags",
                "forge 'old task' --bg",
                TeamSlot::Prompt,
                Some("- fix"),
                "forge --bg -- '- fix'",
            ),
            (
                "replace -- prompt with hyphen prompt keeps --",
                "forge --bg -- '- old'",
                TeamSlot::Prompt,
                Some("- new"),
                "forge --bg -- '- new'",
            ),
            (
                "replace -- prompt with normal prompt drops --",
                "forge --bg -- '- old'",
                TeamSlot::Prompt,
                Some("new task"),
                "forge --bg 'new task'",
            ),
            (
                "remove -- prompt drops -- too",
                "forge --bg -- '- old'",
                TeamSlot::Prompt,
                None,
                "forge --bg",
            ),
            (
                "remove prompt leaves team and flags untouched",
                "forge  'fix auth'   --bg",
                TeamSlot::Prompt,
                None,
                "forge   --bg",
            ),
            (
                "prefixed prompt replace keeps team intact",
                "rimz teams launch forge old --bg",
                TeamSlot::Prompt,
                Some("new"),
                "rimz teams launch forge new --bg",
            ),
            (
                "channel flag untouched by Place edit",
                "forge --channel main",
                TeamSlot::Place,
                None,
                "forge --channel main",
            ),
        ];

        for &(label, query, slot, value, expected) in cases {
            let edited = set_team_flag(query, slot, value);
            assert_eq!(edited, expected, "{label}: query={query:?} value={value:?}");
        }
    }

    #[test]
    fn team_existing_slot_parses_renders_canonically_edits_and_is_dropped_from_explain() {
        let draft = parse_team_ready("forge --bg -w palette-m --budget 5 --existing 'fix auth'");
        assert!(draft.slots().existing);
        assert_eq!(draft.slots().extras, ["--budget", "5"]);
        assert_eq!(
            draft.command_line(),
            "rimz teams launch forge -w palette-m --existing --bg --budget 5 'fix auth'"
        );
        assert!(
            !draft
                .seat_explain_argv("alpha")
                .iter()
                .any(|arg| arg == "--existing")
        );

        let bare_w = parse_team_ready("forge -w --existing 'fix auth'");
        assert_eq!(
            bare_w.command_line(),
            "rimz teams launch forge -w --existing 'fix auth'"
        );

        assert_eq!(
            set_team_flag("forge -w feat", TeamSlot::Existing, Some("--existing")),
            "forge -w feat --existing"
        );
        assert_eq!(
            set_team_flag("forge -w feat --existing --bg", TeamSlot::Existing, None),
            "forge -w feat --bg"
        );
        assert_eq!(
            set_team_flag(
                "forge -w feat --existing --existing",
                TeamSlot::Existing,
                Some("--existing")
            ),
            "forge -w feat --existing"
        );
        assert_eq!(
            set_team_flag("forge -w --existing 'fix auth'", TeamSlot::Existing, None),
            "forge --worktree= 'fix auth'"
        );
    }

    #[test]
    fn set_team_flag_preserves_team_after_leading_flags() {
        let cases = [
            (
                "add prompt after leading flag",
                "--bg forge",
                TeamSlot::Prompt,
                Some("hi"),
                "--bg forge hi",
                Some("hi"),
                None,
            ),
            (
                "replace prompt after leading flag",
                "--bg forge 'old task'",
                TeamSlot::Prompt,
                Some("new"),
                "--bg forge new",
                Some("new"),
                None,
            ),
            (
                "remove absent prompt after leading flag keeps team",
                "--bg forge",
                TeamSlot::Prompt,
                None,
                "--bg forge",
                None,
                None,
            ),
            (
                "replace lane suffix with worktree after leading flag",
                "--bg forge#feat",
                TeamSlot::Place,
                Some("-w other"),
                "--bg forge -w other",
                None,
                Some("other"),
            ),
        ];

        let mut actual = Vec::new();
        let mut expected = Vec::new();
        for (label, query, slot, value, exp_query, exp_prompt, exp_place) in cases {
            let edited = set_team_flag(query, slot, value);
            let parsed = match TeamDraft::parse(&edited) {
                TeamDraftParse::Ready(draft) => {
                    let s = draft.slots();
                    Ok((
                        s.team.to_owned(),
                        s.lane.map(str::to_owned),
                        s.prompt.map(str::to_owned),
                        s.place.map(str::to_owned),
                    ))
                }
                other => Err(format!("{other:?}")),
            };
            actual.push((label, edited, parsed));
            expected.push((
                label,
                exp_query.to_owned(),
                Ok((
                    "forge".to_owned(),
                    None,
                    exp_prompt.map(str::to_owned),
                    exp_place.map(str::to_owned),
                )),
            ));
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn set_team_flag_prompt_after_trailing_end_of_options() {
        let cases = [
            (
                "append hyphen prompt after trailing --",
                "forge --",
                Some("-hi"),
                "forge -- -hi",
                Some("-hi"),
            ),
            (
                "append plain prompt after trailing --",
                "forge --",
                Some("hi"),
                "forge -- hi",
                Some("hi"),
            ),
            (
                "relocate hyphen prompt after trailing --",
                "forge old --",
                Some("-hi"),
                "forge -- -hi",
                Some("-hi"),
            ),
            (
                "relocate hyphen prompt after flags and trailing --",
                "forge old --bg --",
                Some("-hi"),
                "forge --bg -- -hi",
                Some("-hi"),
            ),
            (
                "relocate plain prompt after trailing --",
                "forge old --",
                Some("hi"),
                "forge -- hi",
                Some("hi"),
            ),
        ];

        let mut actual = Vec::new();
        let mut expected = Vec::new();
        for (label, query, value, exp_query, exp_prompt) in cases {
            let edited = set_team_flag(query, TeamSlot::Prompt, value);
            let parsed = match TeamDraft::parse(&edited) {
                TeamDraftParse::Ready(draft) => {
                    let s = draft.slots();
                    Ok((s.team.to_owned(), s.prompt.map(str::to_owned)))
                }
                other => Err(format!("{other:?}")),
            };
            actual.push((label, edited, parsed));
            expected.push((
                label,
                exp_query.to_owned(),
                Ok(("forge".to_owned(), exp_prompt.map(str::to_owned))),
            ));
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn seats_lists_roles_in_definition_order_with_leader_marked_from_config_only() {
        let fixture = PreviewFixture::new();
        std::fs::write(
            fixture.root.path().join("teams/ordered.md"),
            "---\ndescription: Ordered team\nleader: reviewer\nstages: [Work]\nroles:\n  - profile: worker\n    role: scout\n    owns: [Work]\n  - profile: lead\n    role: reviewer\n  - profile: worker\n    role: finisher\n---\nTeam.\n",
        )
        .unwrap();
        std::fs::write(
            fixture.root.path().join("teams/implicit.md"),
            "---\ndescription: Implicit leader team\nstages: [Work]\nroles:\n  - profile: lead\n    role: first\n    owns: [Work]\n  - profile: worker\n    role: second\n---\nTeam.\n",
        )
        .unwrap();
        let config_toml = std::fs::read_to_string(fixture.root.path().join("config.toml")).unwrap();
        let machine = MachineConfig::parse_text(
            &fixture.root.path().join("config.toml"),
            &config_toml,
            fixture.root.path(),
        )
        .unwrap();
        let mut effective = rimz::config::effective::load_with_roots(
            &machine,
            &fixture.project,
            fixture.root.path(),
        )
        .unwrap();
        effective.teams.0.insert(
            "config-only".to_owned(),
            toml::from_str(
                "leader = 'second'\nroles = [{ role = 'first', profile = 'nonexistent-profile' }, { role = 'second', profile = 'also-missing' }]\n",
            )
            .unwrap(),
        );
        let ctx = PreviewContext {
            machine: &machine,
            effective: &effective,
            ..fixture.context(false)
        };

        assert_eq!(
            parse_team_ready("duo").seats(&ctx),
            vec![
                TeamSeat {
                    role: "alpha".to_owned(),
                    is_leader: true,
                },
                TeamSeat {
                    role: "beta".to_owned(),
                    is_leader: false,
                },
            ]
        );
        assert_eq!(
            parse_team_ready("ordered").seats(&ctx),
            vec![
                TeamSeat {
                    role: "scout".to_owned(),
                    is_leader: false,
                },
                TeamSeat {
                    role: "reviewer".to_owned(),
                    is_leader: true,
                },
                TeamSeat {
                    role: "finisher".to_owned(),
                    is_leader: false,
                },
            ]
        );
        assert_eq!(
            parse_team_ready("implicit").seats(&ctx),
            vec![
                TeamSeat {
                    role: "first".to_owned(),
                    is_leader: true,
                },
                TeamSeat {
                    role: "second".to_owned(),
                    is_leader: false,
                },
            ]
        );
        assert_eq!(
            parse_team_ready("config-only").seats(&ctx),
            vec![
                TeamSeat {
                    role: "first".to_owned(),
                    is_leader: false,
                },
                TeamSeat {
                    role: "second".to_owned(),
                    is_leader: true,
                },
            ]
        );
        assert!(parse_team_ready("peer").seats(&ctx).is_empty());
        assert!(parse_team_ready("does-not-exist").seats(&ctx).is_empty());
    }

    #[test]
    fn preview_seat_resolves_seats_applies_team_flags_and_refuses_unknown_roles() {
        let fixture = PreviewFixture::new();
        fixture.exhaust_claude_opus();
        let ctx = fixture.context(true);

        let draft = parse_team_ready("duo --isolation host --budget 5");
        let alpha = draft
            .preview_seat("alpha", &ctx)
            .expect("alpha seat preview");
        assert_eq!(alpha.provider.as_str(), "claude");
        assert_eq!(alpha.model.as_deref(), Some("opus"));
        assert_eq!(
            alpha.model_source,
            Some(TuningSource::Profile("lead".to_owned()))
        );
        assert_eq!(alpha.effort.as_deref(), Some("high"));
        assert_eq!(
            alpha.effort_source,
            Some(TuningSource::Profile("lead".to_owned()))
        );
        assert_eq!(alpha.effort_baseline.as_deref(), Some("high"));
        let account = alpha.account.as_ref().expect("room account preview");
        assert_eq!(account.login.kind.as_str(), "claude");
        assert!(
            matches!(
                account.status,
                rimz::harness::plan::CachedAccountStatus::Unavailable(
                    rimz::agents::TierSkipReason::Exhausted { .. }
                )
            ),
            "expected Exhausted status, got: {:?}",
            account.status
        );
        assert!(
            alpha
                .warnings
                .iter()
                .any(|w| matches!(w, PreviewWarning::AccountUnavailable { .. })),
            "expected AccountUnavailable warning: {:?}",
            alpha.warnings
        );

        let beta = draft.preview_seat("beta", &ctx).expect("beta seat preview");
        assert_eq!(beta.provider.as_str(), "codex");
        assert_eq!(beta.model.as_deref(), Some("astra"));
        assert_eq!(
            beta.model_source,
            Some(TuningSource::Profile("worker".to_owned()))
        );

        let unknown_role = draft.preview_seat("ghost", &ctx);
        assert!(
            matches!(unknown_role, Err(PreviewError::Refused(ref msg)) if msg.contains("ghost") && msg.contains("duo")),
            "unknown role must be Refused, got: {unknown_role:?}"
        );

        let multi_role = draft.preview_seat("alpha,beta", &ctx);
        assert!(
            matches!(multi_role, Err(PreviewError::Refused(_))),
            "comma-separated role must be Refused, got: {multi_role:?}"
        );

        let unknown_team = parse_team_ready("no-such-team").preview_seat("alpha", &ctx);
        assert!(
            matches!(unknown_team, Err(PreviewError::Refused(_))),
            "unknown team must be Refused, got: {unknown_team:?}"
        );

        let run_git = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&fixture.project, &["init", "-q", "-b", "main"]);
        std::fs::write(fixture.project.join("README.md"), "hello\n").unwrap();
        run_git(&fixture.project, &["add", "README.md"]);
        run_git(&fixture.project, &["commit", "-q", "-m", "init"]);
        rimz::worktree::create(
            &fixture.project,
            &fixture.machine.agents.worktree,
            Some("managed-wt"),
            None,
            None,
            false,
            rimz::worktree::LaunchBase::Configured,
        )
        .expect("create managed worktree");

        let repo_ctx = PreviewContext {
            repo_root: Some(&fixture.project),
            ..fixture.context(false)
        };
        assert_eq!(
            parse_team_ready("duo -w fresh-wt")
                .preview_seat("alpha", &repo_ctx)
                .expect("worktree preview")
                .place,
            Some(rimz::worktree::WorktreeClass::New)
        );
        assert_eq!(
            parse_team_ready("duo#managed-wt")
                .preview_seat("alpha", &repo_ctx)
                .expect("lane preview")
                .place,
            Some(rimz::worktree::WorktreeClass::Managed)
        );
        assert_eq!(
            parse_team_ready("duo -w")
                .preview_seat("alpha", &repo_ctx)
                .expect("bare worktree preview")
                .place,
            None
        );
    }

    #[test]
    fn seat_explain_argv_carries_only_plan_relevant_flags_and_parses_through_cli() {
        let plain = parse_team_ready("duo");
        assert_eq!(
            plain.seat_explain_argv("alpha"),
            ["agents", "explain", "duo.alpha"]
        );

        let full = parse_team_ready(
            "duo#feat --bg --isolation scoped --budget 20/day --timeout 15m --description 'run' --report=false --existing --new-tab 'do work'",
        );
        let argv = full.seat_explain_argv("beta");
        assert_eq!(
            argv,
            [
                "agents",
                "explain",
                "duo.beta",
                "--isolation",
                "scoped",
                "--budget",
                "20/day",
            ]
        );
        let cli_argv: Vec<&str> = std::iter::once("rimz")
            .chain(argv.iter().map(String::as_str))
            .collect();
        <crate::cli::Cli as clap::Parser>::try_parse_from(&cli_argv)
            .expect("seat_explain_argv must parse cleanly through rimz CLI");

        let session_budget = parse_team_ready("duo -w demo --budget 5");
        assert_eq!(
            session_budget.seat_explain_argv("alpha"),
            ["agents", "explain", "duo.alpha", "--budget", "5"]
        );
    }

    proptest! {
        #[test]
        fn team_command_line_round_trips_arbitrary_prompts_and_flags(
            use_lane in any::<bool>(),
            place_kind in 0u8..=3,
            bg in any::<bool>(),
            with_budget in any::<bool>(),
            with_isolation in any::<bool>(),
            prompt in proptest::option::of(
                proptest::string::string_regex("[\\x01-\\x1f\\x7fa-zA-Z0-9 _'\"\\\\$#~\\[\\]\\-=:./é]{0,24}")
                    .unwrap()
            ),
        ) {
            let mut query = String::from("forge");
            if use_lane {
                query.push_str("#feat");
            } else {
                match place_kind {
                    1 => query.push_str(" -w"),
                    2 => query.push_str(" -w alpha"),
                    3 => query.push_str(" --worktree=-dash"),
                    _ => {}
                }
            }
            if bg {
                query.push_str(" --bg");
            }
            if with_budget {
                query.push_str(" --budget 5");
            }
            if with_isolation {
                query.push_str(" --isolation host");
            }
            if let Some(prompt_text) = prompt.as_deref() {
                if !use_lane && place_kind == 1 && !bg && !with_budget && !with_isolation {
                    query = set_team_flag(&query, TeamSlot::Prompt, Some(prompt_text));
                } else if prompt_text.starts_with('-') {
                    query.push_str(" -- ");
                    query.push_str(&quote_word(prompt_text));
                } else {
                    query.push(' ');
                    query.push_str(&quote_word(prompt_text));
                }
            }

            let draft = parse_team_ready(&query);
            let line = draft.command_line();
            prop_assert_eq!(
                TeamDraft::parse(&line),
                TeamDraftParse::Ready(draft.clone()),
                "round-trip failed for query={:?} line={:?}",
                query,
                line
            );
            let cli_argv: Vec<String> = std::iter::once("rimz".to_owned())
                .chain(draft.argv())
                .collect();
            prop_assert!(
                <crate::cli::Cli as clap::Parser>::try_parse_from(&cli_argv).is_ok(),
                "CLI rejected argv={:?} from query={:?}",
                cli_argv,
                query
            );
        }

        #[test]
        fn set_team_flag_prompt_round_trips_arbitrary_strings(
            (query, exact_prefix) in proptest::sample::select(vec![
                ("forge  --budget 5.123  --bg", true),
                ("--bg forge", true),
                ("--budget 5.123 --bg forge", true),
                ("-w feat forge", true),
                ("forge --", false),
                ("forge old --", false),
            ]),
            value in proptest::string::string_regex("[\\x01-\\x1f\\x7fa-zA-Z0-9 _'\"\\\\$#~\\[\\]\\-=:./é]{0,24}")
                .unwrap(),
        ) {
            let edited = set_team_flag(query, TeamSlot::Prompt, Some(&value));
            let draft = match TeamDraft::parse(&edited) {
                TeamDraftParse::Ready(draft) => draft,
                other => {
                    prop_assert!(
                        false,
                        "expected Ready for query={:?} value={:?} edited={:?}, got {:?}",
                        query,
                        value,
                        edited,
                        other
                    );
                    unreachable!();
                }
            };
            prop_assert_eq!(draft.slots().team, "forge");
            prop_assert_eq!(draft.slots().prompt, Some(value.as_str()));
            if exact_prefix {
                prop_assert!(
                    edited.starts_with(query),
                    "prefix changed: query={:?} edited={:?}",
                    query,
                    edited
                );
                prop_assert_eq!(set_team_flag(&edited, TeamSlot::Prompt, Some(&value)), edited.clone());
                prop_assert_eq!(set_team_flag(&edited, TeamSlot::Prompt, None), query);
            } else {
                let re_edited = set_team_flag(&edited, TeamSlot::Prompt, Some(&value));
                let re_draft = parse_team_ready(&re_edited);
                prop_assert_eq!(re_draft.slots().team, "forge");
                prop_assert_eq!(re_draft.slots().prompt, Some(value.as_str()));
                prop_assert_eq!(
                    set_team_flag(&re_edited, TeamSlot::Prompt, Some(&value)),
                    re_edited.clone()
                );
                let cleared = parse_team_ready(&set_team_flag(&edited, TeamSlot::Prompt, None));
                prop_assert_eq!(cleared.slots().team, "forge");
                prop_assert_eq!(cleared.slots().prompt, None);
            }
        }
    }
}
