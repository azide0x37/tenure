use serde::{Deserialize, Serialize};

/// The identity a J9 dump agent writes into a filename:
/// `<label>.<YYYYMMDD>.<HHMMSS>.<pid>.<seq>.<ext>`.
///
/// Port of `stamp()` in the workbench's `companions.js`, plus the sequence number, which the
/// folder-level associator uses to break ties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Stamp {
    /// `YYYYMMDD` as written.
    pub date: u32,
    /// `HHMMSS` as written.
    pub time: u32,
    pub pid: u32,
    /// The agent's running file counter. Differs between the files of one event.
    pub seq: Option<u32>,
    /// Seconds since the Unix epoch, reading the stamp as UTC. Only differences are meaningful;
    /// every file of one event is stamped by the same clock.
    pub epoch: i64,
}

impl Stamp {
    /// Find a stamp anywhere in a file name or path. Returns the first match, like the original.
    pub fn parse(name: &str) -> Option<Stamp> {
        let b = name.as_bytes();
        let digits = |from: usize, n: usize| -> bool {
            from + n <= b.len() && b[from..from + n].iter().all(u8::is_ascii_digit)
        };
        let boundary = |i: usize| i == 0 || matches!(b[i - 1], b'.' | b'/' | b'\\');
        let mut i = 0;
        while i + 16 <= b.len() {
            // 8 digits '.' 6 digits '.' 1+ digits, then '.' or end.
            if boundary(i) && digits(i, 8) && b[i + 8] == b'.' && digits(i + 9, 6) && b.get(i + 15) == Some(&b'.') {
                let pid_from = i + 16;
                let mut pid_to = pid_from;
                while pid_to < b.len() && b[pid_to].is_ascii_digit() {
                    pid_to += 1;
                }
                let terminated = pid_to == b.len() || b[pid_to] == b'.';
                if pid_to > pid_from && terminated {
                    let num = |s: &[u8]| std::str::from_utf8(s).ok().and_then(|s| s.parse::<u32>().ok());
                    let (date, time, pid) = (num(&b[i..i + 8]), num(&b[i + 9..i + 15]), num(&b[pid_from..pid_to]));
                    if let (Some(date), Some(time), Some(pid)) = (date, time, pid) {
                        // Optional sequence: ".NNNN" followed by '.' or end.
                        let mut seq = None;
                        if pid_to < b.len() {
                            let s = pid_to + 1;
                            let mut e = s;
                            while e < b.len() && b[e].is_ascii_digit() {
                                e += 1;
                            }
                            if e > s && e - s <= 6 && (e == b.len() || b[e] == b'.') {
                                seq = num(&b[s..e]);
                            }
                        }
                        return Some(Stamp { date, time, pid, seq, epoch: epoch(date, time) });
                    }
                }
            }
            i += 1;
        }
        None
    }

    /// Absolute distance between two capture times, in seconds.
    pub fn distance(&self, other: &Stamp) -> i64 {
        (self.epoch - other.epoch).abs()
    }

    /// `2020-08-04 02:59:44`
    pub fn display_time(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.date / 10000,
            self.date / 100 % 100,
            self.date % 100,
            self.time / 10000,
            self.time / 100 % 100,
            self.time % 100
        )
    }
}

fn epoch(date: u32, time: u32) -> i64 {
    let (y, m, d) = ((date / 10000) as i64, (date / 100 % 100) as i64, (date % 100) as i64);
    let (hh, mm, ss) = ((time / 10000) as i64, (time / 100 % 100) as i64, (time % 100) as i64);
    days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss
}

/// Days since 1970-01-01 in the proleptic Gregorian calendar. Out-of-range months and days roll
/// over the way `Date.UTC` does, so a malformed stamp still orders consistently.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y + (m - 1).div_euclid(12);
    let m = (m - 1).rem_euclid(12) + 1;
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_agent_label() {
        let s = Stamp::parse("heapdump.20200804.025944.3576.0002.phd").unwrap();
        assert_eq!((s.date, s.time, s.pid, s.seq), (20200804, 25944, 3576, Some(2)));
        assert_eq!(s.display_time(), "2020-08-04 02:59:44");
        // 2020-08-04T02:59:44Z
        assert_eq!(s.epoch, 1_596_509_984);
    }

    #[test]
    fn paths_and_embedded_names() {
        let s = Stamp::parse(r"C:\Dumps\incident-7\Snap.20200804.025944.3576.0006.trc").unwrap();
        assert_eq!(s.pid, 3576);
        let s = Stamp::parse("/tmp/javacore.20261204.101333.82225.0002.txt").unwrap();
        assert_eq!((s.pid, s.seq), (82225, Some(2)));
        // A stamp with no sequence and no extension is still a stamp.
        let s = Stamp::parse("core.20200804.025942.3576").unwrap();
        assert_eq!((s.pid, s.seq), (3576, None));
    }

    #[test]
    fn rejects_lookalikes() {
        assert!(Stamp::parse("renamed.phd").is_none());
        assert!(Stamp::parse("build-20200804.025944").is_none());
        assert!(Stamp::parse("x20200804.025944.3576.phd").is_none(), "must start at a boundary");
        assert!(Stamp::parse("a.20200804.025944.35x6.phd").is_none(), "pid must be all digits");
    }

    #[test]
    fn distance_spans_midnight() {
        let a = Stamp::parse("core.20200804.235958.1.0001.dmp").unwrap();
        let b = Stamp::parse("heapdump.20200805.000003.1.0002.phd").unwrap();
        assert_eq!(a.distance(&b), 5);
    }
}
