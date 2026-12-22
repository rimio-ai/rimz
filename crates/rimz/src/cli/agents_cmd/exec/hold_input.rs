use std::time::{Duration, Instant};

const ESC_HOLD: Duration = Duration::from_millis(50);
const REPORT_HOLD: Duration = Duration::from_millis(200);
const INTRODUCER_BYTES: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputDecision {
    None,
    Wake(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape {
        since: Instant,
    },
    Ss3 {
        since: Instant,
    },
    Csi {
        since: Instant,
        private: bool,
        saw_param: bool,
        saw_inter: bool,
    },
    X10Mouse {
        since: Instant,
        remaining: u8,
    },
    String {
        since: Instant,
        esc: bool,
    },
}

#[derive(Debug)]
pub(super) struct HoldInputClassifier {
    state: State,
    seq_bytes: usize,
}

impl HoldInputClassifier {
    pub(super) fn new() -> Self {
        Self {
            state: State::Ground,
            seq_bytes: 0,
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::Ground => None,
            State::Escape { since } | State::Ss3 { since } => Some(since + ESC_HOLD),
            State::Csi { since, .. }
            | State::X10Mouse { since, .. }
            | State::String { since, .. } => Some(since + REPORT_HOLD),
        }
    }

    pub(super) fn poll_timeout(&mut self, now: Instant) -> InputDecision {
        match self.state {
            State::Escape { since } | State::Ss3 { since } if now >= since + ESC_HOLD => {
                let bytes = self.seq_bytes.max(1);
                self.reset();
                InputDecision::Wake(bytes)
            }
            State::Csi { since, .. }
            | State::X10Mouse { since, .. }
            | State::String { since, .. }
                if now >= since + REPORT_HOLD =>
            {
                let bytes = self.seq_bytes;
                self.reset();
                if bytes == INTRODUCER_BYTES {
                    InputDecision::Wake(bytes)
                } else {
                    InputDecision::None
                }
            }
            _ => InputDecision::None,
        }
    }

    pub(super) fn feed(&mut self, bytes: &[u8], now: Instant) -> InputDecision {
        for (idx, &byte) in bytes.iter().enumerate() {
            if let InputDecision::Wake(trigger_bytes) = self.step(byte, now) {
                let remaining = bytes.len().saturating_sub(idx + 1);
                self.reset();
                return InputDecision::Wake(trigger_bytes + remaining);
            }
        }
        InputDecision::None
    }

    fn reset(&mut self) {
        self.state = State::Ground;
        self.seq_bytes = 0;
    }

    fn step(&mut self, byte: u8, now: Instant) -> InputDecision {
        match self.state {
            State::Ground => {
                if byte == b'\x1b' {
                    self.state = State::Escape { since: now };
                    self.seq_bytes = 1;
                    InputDecision::None
                } else {
                    InputDecision::Wake(1)
                }
            }
            State::Escape { .. } => {
                self.seq_bytes += 1;
                match byte {
                    b'[' => {
                        self.state = State::Csi {
                            since: now,
                            private: false,
                            saw_param: false,
                            saw_inter: false,
                        };
                        InputDecision::None
                    }
                    b'O' => {
                        self.state = State::Ss3 { since: now };
                        InputDecision::None
                    }
                    b']' | b'P' | b'_' | b'^' | b'X' => {
                        self.state = State::String {
                            since: now,
                            esc: false,
                        };
                        InputDecision::None
                    }
                    _ => InputDecision::Wake(self.seq_bytes),
                }
            }
            State::Ss3 { .. } => {
                self.seq_bytes += 1;
                InputDecision::Wake(self.seq_bytes)
            }
            State::Csi {
                since,
                private,
                saw_param,
                saw_inter,
            } => {
                if byte == b'\x1b' {
                    self.state = State::Escape { since: now };
                    self.seq_bytes = 1;
                    return InputDecision::None;
                }
                self.seq_bytes += 1;
                if (0x40..=0x7e).contains(&byte) {
                    if private {
                        self.reset();
                        return InputDecision::None;
                    }
                    if byte == b'M' && !saw_param && !saw_inter {
                        self.state = State::X10Mouse {
                            since,
                            remaining: 3,
                        };
                        return InputDecision::None;
                    }
                    if matches!(
                        byte,
                        b'n' | b'c' | b'R' | b'y' | b't' | b'I' | b'O' | b'M' | b'm'
                    ) {
                        self.reset();
                        return InputDecision::None;
                    }
                    return InputDecision::Wake(self.seq_bytes);
                }
                if (0x30..=0x3f).contains(&byte) && !saw_inter {
                    if self.seq_bytes == INTRODUCER_BYTES + 1
                        && matches!(byte, b'?' | b'>' | b'=' | b'<')
                    {
                        self.state = State::Csi {
                            since,
                            private: true,
                            saw_param,
                            saw_inter,
                        };
                        return InputDecision::None;
                    }
                    if (0x30..=0x3b).contains(&byte) {
                        self.state = State::Csi {
                            since,
                            private,
                            saw_param: true,
                            saw_inter,
                        };
                        return InputDecision::None;
                    }
                    self.reset();
                    return InputDecision::None;
                }
                if (0x20..=0x2f).contains(&byte) {
                    self.state = State::Csi {
                        since,
                        private,
                        saw_param,
                        saw_inter: true,
                    };
                    return InputDecision::None;
                }
                self.reset();
                if byte < 0x20 {
                    InputDecision::Wake(1)
                } else {
                    InputDecision::None
                }
            }
            State::X10Mouse { since, remaining } => {
                if remaining <= 1 {
                    self.reset();
                } else {
                    self.state = State::X10Mouse {
                        since,
                        remaining: remaining - 1,
                    };
                }
                InputDecision::None
            }
            State::String { since, esc } => {
                self.seq_bytes += 1;
                if byte == 0x07 || (esc && byte == b'\\') {
                    self.reset();
                } else {
                    self.state = State::String {
                        since,
                        esc: byte == b'\x1b',
                    };
                }
                InputDecision::None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROBE_REPORTS: &[(&str, &[u8])] = &[
        ("theme dark", b"\x1b[?997;1n"),
        ("theme light", b"\x1b[?997;2n"),
        ("focus in", b"\x1b[I"),
        ("focus out", b"\x1b[O"),
        (
            "queued 39-byte burst",
            b"\x1b[O\x1b[?997;2n\x1b[?997;1n\x1b[?997;2n\x1b[?997;1n",
        ),
        ("osc 11 st", b"\x1b]11;rgb:1111/1111/1111\x1b\\"),
        ("osc 10 st", b"\x1b]10;rgb:eeee/eeee/eeee\x1b\\"),
        ("osc 4 st", b"\x1b]4;1;rgb:cccc/0000/0000\x1b\\"),
        ("osc 11 bel", b"\x1b]11;rgb:1111/1111/1111\x07"),
        ("da1", b"\x1b[?1;2c"),
        ("da2", b"\x1b[>84;0;0c"),
        ("xtversion dcs", b"\x1bP>|tmux 3.8\x1b\\"),
        ("decrpm", b"\x1b[?2026;2$y"),
        ("cpr", b"\x1b[1;1R"),
        ("xtwinops resize", b"\x1b[4;980;2000t"),
        ("in-band resize", b"\x1b[48;24;80;0;0t"),
        ("sgr mouse move", b"\x1b[<35;20;10M"),
        ("sgr mouse press", b"\x1b[<0;20;10M"),
        ("sgr mouse release", b"\x1b[<0;20;10m"),
        ("sgr mouse wheel", b"\x1b[<64;20;10M"),
        ("x10 mouse", b"\x1b[M !!"),
        ("urxvt mouse", b"\x1b[32;20;10M"),
        ("kitty query reply", b"\x1b[?1u"),
        ("apc reply", b"\x1b_Gok\x1b\\"),
        ("pm reply", b"\x1b^note\x1b\\"),
        ("sos reply", b"\x1bXdata\x1b\\"),
    ];

    const PROBE_KEYS: &[(&str, &[u8], usize)] = &[
        ("plain key", b"x", 1),
        ("csi up arrow", b"\x1b[A", 3),
        ("ss3 up arrow", b"\x1bOA", 3),
        ("ctrl-c", b"\x03", 1),
        ("kitty ctrl-c", b"\x1b[99;5u", 7),
        ("kitty esc", b"\x1b[27u", 5),
        ("modifyOtherKeys ctrl-c", b"\x1b[27;5;99~", 10),
        ("alt-x", b"\x1bx", 2),
        ("double esc", b"\x1b\x1b", 2),
        ("plain paste", b"hi", 2),
        ("bracketed paste", b"\x1b[200~hi\x1b[201~", 14),
        ("utf-8 key", "é".as_bytes(), 2),
        ("shift-tab", b"\x1b[Z", 3),
    ];

    #[test]
    fn drops_every_probe_report_whole_and_across_every_split() {
        let t0 = Instant::now();
        for &(name, bytes) in PROBE_REPORTS {
            let mut whole = HoldInputClassifier::new();
            assert_eq!(
                whole.feed(bytes, t0),
                InputDecision::None,
                "{name} must not wake whole"
            );
            assert_eq!(whole.deadline(), None, "{name} must return to ground");
            assert_eq!(
                whole.poll_timeout(t0 + REPORT_HOLD),
                InputDecision::None,
                "{name} must not wake on timeout"
            );

            for split in 1..bytes.len() {
                let mut split_cls = HoldInputClassifier::new();
                assert_eq!(
                    split_cls.feed(&bytes[..split], t0),
                    InputDecision::None,
                    "{name} prefix split {split} must not wake"
                );
                assert_eq!(
                    split_cls.feed(&bytes[split..], t0 + Duration::from_millis(10)),
                    InputDecision::None,
                    "{name} suffix split {split} must not wake"
                );
                assert_eq!(
                    split_cls.deadline(),
                    None,
                    "{name} split {split} must return to ground"
                );
            }
        }
    }

    #[test]
    fn wakes_on_every_probe_key_whole_and_split() {
        let t0 = Instant::now();
        for &(name, bytes, expected_len) in PROBE_KEYS {
            let mut whole = HoldInputClassifier::new();
            assert_eq!(
                whole.feed(bytes, t0),
                InputDecision::Wake(expected_len),
                "{name} must wake whole"
            );

            for split in 1..bytes.len() {
                let mut split_cls = HoldInputClassifier::new();
                let first = split_cls.feed(&bytes[..split], t0);
                let decision = match first {
                    InputDecision::Wake(n) => InputDecision::Wake(n + (bytes.len() - split)),
                    InputDecision::None => {
                        split_cls.feed(&bytes[split..], t0 + Duration::from_millis(10))
                    }
                };
                assert_eq!(
                    decision,
                    InputDecision::Wake(expected_len),
                    "{name} must wake at split {split}"
                );
            }
        }
    }

    #[test]
    fn key_next_to_report_in_same_read_still_wakes() {
        let t0 = Instant::now();
        for &(name, report) in PROBE_REPORTS {
            let mut after = report.to_vec();
            after.push(b'x');
            let mut cls = HoldInputClassifier::new();
            assert_eq!(
                cls.feed(&after, t0),
                InputDecision::Wake(1),
                "key after {name} must wake"
            );

            let mut before = vec![b'x'];
            before.extend_from_slice(report);
            let mut cls = HoldInputClassifier::new();
            assert_eq!(
                cls.feed(&before, t0),
                InputDecision::Wake(before.len()),
                "key before {name} must wake"
            );
        }
    }

    #[test]
    fn lone_esc_and_bare_ss3_wake_after_esc_hold_while_truncated_reports_drop() {
        let t0 = Instant::now();

        let mut esc = HoldInputClassifier::new();
        assert_eq!(esc.feed(b"\x1b", t0), InputDecision::None);
        assert_eq!(esc.deadline(), Some(t0 + ESC_HOLD));
        assert_eq!(
            esc.poll_timeout(t0 + ESC_HOLD - Duration::from_millis(1)),
            InputDecision::None
        );
        assert_eq!(esc.poll_timeout(t0 + ESC_HOLD), InputDecision::Wake(1));

        let mut report_then_esc = HoldInputClassifier::new();
        assert_eq!(
            report_then_esc.feed(b"\x1b[?997;1n\x1b", t0),
            InputDecision::None
        );
        assert_eq!(
            report_then_esc.poll_timeout(t0 + ESC_HOLD),
            InputDecision::Wake(1)
        );

        let mut alt_o = HoldInputClassifier::new();
        assert_eq!(alt_o.feed(b"\x1bO", t0), InputDecision::None);
        assert_eq!(alt_o.poll_timeout(t0 + ESC_HOLD), InputDecision::Wake(2));

        for truncated in [
            b"\x1b[?997;".as_slice(),
            b"\x1b]11;rgb:1111",
            b"\x1bP>|tmux",
            b"\x1b[M !",
        ] {
            let mut cls = HoldInputClassifier::new();
            assert_eq!(cls.feed(truncated, t0), InputDecision::None);
            assert_eq!(cls.deadline(), Some(t0 + REPORT_HOLD));
            assert_eq!(cls.poll_timeout(t0 + REPORT_HOLD), InputDecision::None);
            assert_eq!(cls.deadline(), None);
        }
    }

    #[test]
    fn alt_with_a_report_introducer_alone_is_a_key() {
        let t0 = Instant::now();
        for key in [b"\x1b[", b"\x1b]", b"\x1bP", b"\x1b_", b"\x1b^", b"\x1bX"] {
            let mut cls = HoldInputClassifier::new();
            assert_eq!(cls.feed(key, t0), InputDecision::None);
            assert_eq!(
                cls.poll_timeout(t0 + REPORT_HOLD),
                InputDecision::Wake(2),
                "{key:?}"
            );
        }
    }

    #[test]
    fn a_report_of_any_length_is_dropped_to_its_end() {
        let t0 = Instant::now();
        let mut clipboard = b"\x1b]52;c;".to_vec();
        clipboard.resize(100_000, b'A');
        clipboard.extend_from_slice(b"\x1b\\");
        let mut attributes = b"\x1b[?1".to_vec();
        for _ in 0..200 {
            attributes.extend_from_slice(b";22");
        }
        attributes.push(b'c');
        for report in [clipboard, attributes] {
            let mut cls = HoldInputClassifier::new();
            for chunk in report.chunks(256) {
                assert_eq!(cls.feed(chunk, t0), InputDecision::None);
            }
            assert_eq!(cls.deadline(), None);
        }
    }
}
