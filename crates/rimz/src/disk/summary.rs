use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::iter::Sum;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::utils::tokens;

const TOKEN_SAMPLE_BYTES: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSummary {
    pub bytes: u64,
    pub lines: u64,
    #[serde(default)]
    pub tokens: u64,
}

impl FileSummary {
    pub fn measure(path: &Path) -> io::Result<Self> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut summary = Self::default();
        let mut sample = Vec::new();
        let mut last = None;
        loop {
            let buffer = match reader.fill_buf() {
                Ok(buffer) => buffer,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            };
            if buffer.is_empty() {
                break;
            }
            let len = buffer.len();
            let room = TOKEN_SAMPLE_BYTES.saturating_sub(sample.len());
            sample.extend_from_slice(&buffer[..len.min(room)]);
            summary.bytes += len as u64;
            summary.lines += buffer.iter().filter(|&&byte| byte == b'\n').count() as u64;
            last = buffer.last().copied();
            reader.consume(len);
        }
        if last.is_some_and(|byte| byte != b'\n') {
            summary.lines += 1;
        }
        summary.tokens = scaled_estimate(&sample, summary.bytes);
        Ok(summary)
    }

    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    pub fn label(&self) -> String {
        let lines = match self.lines {
            1 => "1 line".to_owned(),
            lines => format!("{lines} lines"),
        };
        format!("{} tokens, {lines}", approx_tokens(self.tokens))
    }
}

fn scaled_estimate(sample: &[u8], bytes: u64) -> u64 {
    let sample_len = sample.len() as u64;
    if sample_len == 0 {
        return 0;
    }
    let sampled = tokens::estimate(&String::from_utf8_lossy(sample));
    if bytes <= sample_len {
        return sampled;
    }
    let scaled = u128::from(sampled) * u128::from(bytes) + u128::from(sample_len / 2);
    u64::try_from(scaled / u128::from(sample_len)).unwrap_or(u64::MAX)
}

fn approx_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        return "<1k".to_owned();
    }
    let tokens = u128::from(tokens);
    let thousand_tenths = (tokens + 50) / 100;
    if thousand_tenths < 100 {
        return format!("~{}k", tenths_label(thousand_tenths));
    }
    let thousands = (tokens + 500) / 1_000;
    if thousands < 1_000 {
        return format!("~{thousands}k");
    }
    let million_tenths = (tokens + 50_000) / 100_000;
    if million_tenths < 100 {
        return format!("~{}M", tenths_label(million_tenths));
    }
    format!("~{}M", (tokens + 500_000) / 1_000_000)
}

fn tenths_label(tenths: u128) -> String {
    match tenths % 10 {
        0 => (tenths / 10).to_string(),
        decimal => format!("{}.{decimal}", tenths / 10),
    }
}

impl Sum for FileSummary {
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::default(), |mut total, summary| {
            total.bytes = total.bytes.saturating_add(summary.bytes);
            total.lines = total.lines.saturating_add(summary.lines);
            total.tokens = total.tokens.saturating_add(summary.tokens);
            total
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approx_tokens_rounds_to_one_significant_step() {
        for (tokens, label) in [
            (0, "<1k"),
            (999, "<1k"),
            (1_000, "~1k"),
            (1_049, "~1k"),
            (1_250, "~1.3k"),
            (9_949, "~9.9k"),
            (9_950, "~10k"),
            (22_400, "~22k"),
            (999_499, "~999k"),
            (999_500, "~1M"),
            (1_234_567, "~1.2M"),
            (12_600_000, "~13M"),
        ] {
            assert_eq!(approx_tokens(tokens), label, "{tokens}");
        }
    }

    #[test]
    fn approx_tokens_handles_near_u64_max_without_overflow() {
        assert_eq!(approx_tokens(u64::MAX), "~18446744073710M");
        assert_eq!(approx_tokens(u64::MAX - 500_000), "~18446744073709M");
    }

    #[test]
    fn file_summary_sum_saturates_on_overflow() {
        let total: FileSummary = [
            FileSummary {
                bytes: u64::MAX,
                lines: u64::MAX,
                tokens: u64::MAX,
            },
            FileSummary {
                bytes: 1,
                lines: 1,
                tokens: 1,
            },
        ]
        .into_iter()
        .sum();
        assert_eq!(
            total,
            FileSummary {
                bytes: u64::MAX,
                lines: u64::MAX,
                tokens: u64::MAX,
            }
        );
    }

    #[test]
    fn file_summary_measure_retries_interrupted_reads() {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        static GOT_SIGNAL: AtomicBool = AtomicBool::new(false);

        extern "C" fn handle_usr1(_: i32) {
            GOT_SIGNAL.store(true, Ordering::Relaxed);
        }

        if std::env::var_os("RIMZ_TEST_SUMMARY_EINTR").is_none() {
            let mut blocked = nix::sys::signal::SigSet::empty();
            blocked.add(nix::sys::signal::Signal::SIGUSR1);
            let mut previous = nix::sys::signal::SigSet::empty();
            nix::sys::signal::pthread_sigmask(
                nix::sys::signal::SigmaskHow::SIG_BLOCK,
                Some(&blocked),
                Some(&mut previous),
            )
            .unwrap();
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "disk::summary::tests::file_summary_measure_retries_interrupted_reads",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("RIMZ_TEST_SUMMARY_EINTR", "1")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn();
            nix::sys::signal::pthread_sigmask(
                nix::sys::signal::SigmaskHow::SIG_SETMASK,
                Some(&previous),
                None,
            )
            .unwrap();
            let output = child.unwrap().wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("stream.fifo");
        nix::unistd::mkfifo(
            &fifo,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .unwrap();

        let action = nix::sys::signal::SigAction::new(
            nix::sys::signal::SigHandler::Handler(handle_usr1),
            nix::sys::signal::SaFlags::empty(),
            nix::sys::signal::SigSet::empty(),
        );
        #[expect(
            unsafe_code,
            reason = "test child installs an async-signal-safe no-op SIGUSR1 handler without SA_RESTART"
        )]
        // SAFETY: handle_usr1 only performs a relaxed atomic store, which is async-signal-safe.
        unsafe {
            nix::sys::signal::sigaction(nix::sys::signal::Signal::SIGUSR1, &action).unwrap();
        }

        let writer_path = fifo.clone();
        let writer = std::thread::spawn(move || {
            let mut file = File::options().write(true).open(&writer_path).unwrap();
            file.write_all(&vec![b'a'; 128 * 1024]).unwrap();
            file.flush().unwrap();
            std::thread::sleep(Duration::from_millis(20));
            for _ in 0..50 {
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::this(),
                    nix::sys::signal::Signal::SIGUSR1,
                );
                if GOT_SIGNAL.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(10));
            let _ = file.write_all(b"\nbeta\n");
        });

        let mut unblocked = nix::sys::signal::SigSet::empty();
        unblocked.add(nix::sys::signal::Signal::SIGUSR1);
        nix::sys::signal::pthread_sigmask(
            nix::sys::signal::SigmaskHow::SIG_UNBLOCK,
            Some(&unblocked),
            None,
        )
        .unwrap();

        let summary = FileSummary::measure(&fifo).unwrap();
        writer.join().unwrap();
        assert!(GOT_SIGNAL.load(Ordering::Relaxed));
        assert_eq!(summary.bytes, 128 * 1024 + 6);
        assert_eq!(summary.lines, 2);
    }
}
