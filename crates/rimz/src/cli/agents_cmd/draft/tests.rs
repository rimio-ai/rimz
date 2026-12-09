use super::*;
use proptest::prelude::*;
use rimz::config::MachineConfig;
use rimz::config::effective::LaunchAgents;
use rimz::harness::plan::LaunchFinalizeWarning;
use rimz::harness::spec::TuningSource;
use rimz::ids::AgentKind;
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
        // Documented deviations: NUL is preserved as `\0` (no C-string truncation) and
        // non-scalar Unicode escapes decode to the replacement character.
        ("$'a\\x00b'", "a\0b"),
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

proptest! {
    #[test]
    fn lex_of_quote_word_round_trips_arbitrary_strings(word in any::<String>()) {
        let quoted = quote_word(&word);
        let lexed = lex(&quoted);
        prop_assert_eq!(lexed, Ok(vec![word.clone()]), "quoted={:?}", quoted);
    }

    #[test]
    fn lex_of_quote_word_round_trips_adversarial_shell_strings(
        word in proptest::string::string_regex("[\\x00-\\x1f\\x7fa-zA-Z0-9 _'\"\\\\$#~\\[\\]\\-=:./é]{0,40}")
            .unwrap()
    ) {
        let quoted = quote_word(&word);
        let lexed = lex(&quoted);
        prop_assert_eq!(lexed, Ok(vec![word.clone()]), "quoted={:?}", quoted);
    }
}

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
}

#[test]
fn parse_errors_are_one_line_and_name_the_flag() {
    let exact_cases = [
        (
            "brainstormer --modle opus",
            "--modle is not a launch flag: did you mean --model?",
        ),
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
        harness
            .starts_with("--harness: 'bogus': unknown harness `bogus`; valid harnesses: claude, "),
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
}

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
        // Unmodelled flags keep typed order and raw values (no lossy BudgetSpec re-spelling).
        (
            "brainstormer --budget 5.123 --account work --existing",
            "rimz agents launch brainstormer --budget 5.123 --account work --existing",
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

struct PreviewFixture {
    _root: tempfile::TempDir,
    machine: MachineConfig,
    effective: LaunchAgents,
    runtime: RuntimePaths,
    state: StatePaths,
}

impl PreviewFixture {
    fn new() -> Self {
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

        let machine =
            MachineConfig::parse_text(&root.path().join("config.toml"), config_toml, root.path())
                .unwrap();
        let effective =
            rimz::config::effective::load_with_roots(&machine, &project, root.path()).unwrap();
        let id = WorkspaceId::from_project_root(&project);
        let runtime = RuntimePaths::under(id.clone(), root.path()).unwrap();
        let state = StatePaths::under(id, root.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        Self {
            _root: root,
            machine,
            effective,
            runtime,
            state,
        }
    }

    fn context(&self, with_room: bool) -> PreviewContext<'_> {
        PreviewContext {
            snapshot: None,
            machine: &self.machine,
            effective: &self.effective,
            room: with_room.then_some((&self.runtime, &self.state)),
            lane: None,
        }
    }

    fn exhaust_claude_opus(&self) {
        let reset = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1);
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
        tiered
            .warnings
            .iter()
            .any(|warning| matches!(warning, LaunchFinalizeWarning::TierMoved { .. })),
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
fn modeled_arg_ids_exist_on_real_launch_command() {
    let launch_cmd = launch_subcommand(cli_command());
    let missing: Vec<&str> = MODELED_ARG_IDS
        .iter()
        .copied()
        .filter(|id| !launch_cmd.get_arguments().any(|arg| arg.get_id() == *id))
        .collect();
    assert!(
        missing.is_empty(),
        "MODELED_ARG_IDS contains ids absent from `rimz agents launch`: {missing:?}"
    );
}
