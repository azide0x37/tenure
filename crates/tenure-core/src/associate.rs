//! Which files belong to the same dump event.
//!
//! [`group`] is a pure function from "every stable file we know about" to a list of
//! [`Grouping`]s. It is re-run from scratch on every change — the inputs are tens of files, not
//! millions — which makes the result independent of arrival order and trivially testable.
//!
//! The contradiction rules are a port of `association()` in the workbench's `companions.js`.
//! What is new is the folder-level part: choosing between several candidate heap dumps, and
//! grading a link instead of asking the operator to tick a box every time.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{DumpKind, FileIdentity, Stamp};

/// Files of one event are stamped within this many seconds of each other. The system dump is
/// stamped first and the heap dump can follow a few seconds later.
pub const NEAR_WINDOW_SECS: i64 = 15;

/// How sure Tenure is that a companion belongs with its heap dump.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Grade {
    /// Joined. The run may use this file for address joins (thread roots, loaders, core fields).
    Confirmed,
    /// Probably the same event. Shown with its reason; used only after the user confirms.
    Tentative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// The file the instance is named after: its heap source, or the first companion of an
    /// instance that has no heap dump yet.
    Anchor,
    /// Holds the instance's slot for its kind.
    Joined,
    /// Same kind as a joined member, but a weaker match. Kept visible, never used by a run.
    Alternate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub path: PathBuf,
    pub kind: DumpKind,
    pub role: Role,
    pub grade: Grade,
    /// Why this file is here, in words a person can check against the filenames.
    pub reason: String,
    /// Seconds between this file's capture time and the heap dump's, when both are known.
    pub delta_secs: Option<i64>,
    /// The user said "same event" for this pair.
    pub stated: bool,
}

impl Member {
    /// A run may read this file.
    pub fn usable(&self) -> bool {
        self.role != Role::Alternate && self.grade == Grade::Confirmed
    }
}

/// One dump event as far as the filenames and headers can tell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grouping {
    /// Path of the anchor member. Stable for the life of the instance unless a heap dump
    /// arrives for a heap-less group.
    pub anchor: PathBuf,
    /// The heap source, if one has arrived.
    pub heap: Option<PathBuf>,
    /// The event's capture identity: the heap dump's stamp, else the anchor's.
    pub stamp: Option<Stamp>,
    /// Anchor first, then joined members in kind order, then alternates.
    pub members: Vec<Member>,
}

impl Grouping {
    pub fn member(&self, kind: DumpKind) -> Option<&Member> {
        self.members.iter().find(|m| m.kind == kind && m.role != Role::Alternate)
    }

    pub fn usable(&self, kind: DumpKind) -> Option<&Member> {
        self.member(kind).filter(|m| m.usable())
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.members.iter().any(|m| m.path == path)
    }

    /// Heap dump, javacore, core and Snap are all present and joined.
    pub fn complete(&self) -> bool {
        self.heap.is_some()
            && [DumpKind::Javacore, DumpKind::Core, DumpKind::Snap].iter().all(|k| self.usable(*k).is_some())
    }
}

/// The user's explicit decisions. They survive regrouping.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Confirmations {
    /// (heap, companion): "these are the same event". Overrides time distance, never a
    /// PID, build or pointer-width contradiction.
    pub same: HashSet<(PathBuf, PathBuf)>,
    /// (heap, companion): "these are not the same event".
    pub apart: HashSet<(PathBuf, PathBuf)>,
}

impl Confirmations {
    fn is_same(&self, heap: &Path, companion: &Path) -> bool {
        self.same.contains(&(heap.to_path_buf(), companion.to_path_buf()))
    }
    fn is_apart(&self, heap: &Path, companion: &Path) -> bool {
        self.apart.contains(&(heap.to_path_buf(), companion.to_path_buf()))
    }
}

/// Outcome of comparing one heap dump with one companion, before any ranking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The two files cannot be the same event.
    Conflict(&'static str),
    /// Nothing contradicts it. `delta` is the capture-time distance when both sides are stamped.
    Open { delta: Option<i64> },
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The contradiction rules, in the workbench's order.
pub fn verdict(heap: &FileIdentity, other: &FileIdentity) -> Verdict {
    if other.self_conflict() {
        return Verdict::Conflict("Companion filename conflicts with its embedded identity.");
    }
    let a = heap.effective_stamp();
    let b = other.effective_stamp();
    let clash = |x: Option<u32>, y: Option<u32>| matches!((x, y), (Some(x), Some(y)) if x != y);
    let (ap, bp) = (a.map(|s| s.pid), b.map(|s| s.pid));
    if clash(ap, other.pid) || clash(bp, other.pid) || clash(ap, bp) || clash(heap.pid, other.pid) {
        return Verdict::Conflict("Process IDs disagree.");
    }
    if let (Some(x), Some(y)) = (&heap.build, &other.build) {
        if normalize(x) != normalize(y) {
            return Verdict::Conflict("JVM build strings disagree.");
        }
    }
    if let (Some(x), Some(y)) = (heap.pointer_bytes, other.pointer_bytes) {
        if x != y {
            return Verdict::Conflict("Pointer widths disagree.");
        }
    }
    Verdict::Open { delta: a.zip(b).map(|(a, b)| a.distance(&b)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Stated,
    Strong,
    Near,
    Batch,
}

#[derive(Debug, Clone, Copy)]
struct Candidate {
    heap: usize,
    class: Class,
    delta: Option<i64>,
    /// Distance between sequence numbers; smaller is likelier the same agent run.
    seq_gap: u32,
}

impl Candidate {
    fn rank(&self) -> (Class, i64, u32) {
        (self.class, self.delta.unwrap_or(i64::MAX), self.seq_gap)
    }
}

struct Assigned {
    companion: usize,
    heap: usize,
    class: Class,
    grade: Grade,
    reason: String,
    delta: Option<i64>,
}

fn same_arrival_group(a: &FileIdentity, b: &FileIdentity) -> bool {
    match (a.batch(), b.batch()) {
        (Some(x), Some(y)) => x == y,
        // Two files that were already sitting in the same folder at startup.
        (None, None) => a.path.parent() == b.path.parent(),
        _ => false,
    }
}

fn pid_phrase(heap: &FileIdentity, other: &FileIdentity) -> String {
    match heap.effective_pid().or(other.effective_pid()) {
        Some(pid) => format!("PID {pid}"),
        None => "Process".to_string(),
    }
}

/// Group every known file into dump instances.
///
/// Deterministic: the result depends only on the set of identities and confirmations, not on
/// the order they were learned in.
pub fn group(files: &[FileIdentity], confirmations: &Confirmations) -> Vec<Grouping> {
    let mut order: Vec<&FileIdentity> = files.iter().collect();
    order.sort_by(|a, b| a.path.cmp(&b.path));
    order.dedup_by(|a, b| a.path == b.path);

    let heaps: Vec<&FileIdentity> = order.iter().copied().filter(|f| f.kind.is_heap()).collect();
    let companions: Vec<&FileIdentity> = order.iter().copied().filter(|f| f.kind.is_companion()).collect();

    // 1. Every companion lists the heap dumps it could belong to.
    let mut candidates: Vec<Vec<Candidate>> = Vec::with_capacity(companions.len());
    for c in &companions {
        let mut list = Vec::new();
        for (hi, h) in heaps.iter().enumerate() {
            // HPROF is analysed on its own; J9 companions attach to PHDs only.
            if h.kind != DumpKind::Phd || confirmations.is_apart(&h.path, &c.path) {
                continue;
            }
            let Verdict::Open { delta } = verdict(h, c) else { continue };
            let class = if confirmations.is_same(&h.path, &c.path) {
                Class::Stated
            } else {
                match delta {
                    Some(0) => Class::Strong,
                    Some(d) if d <= NEAR_WINDOW_SECS && c.kind == DumpKind::Core => Class::Strong,
                    Some(d) if d <= NEAR_WINDOW_SECS => Class::Near,
                    Some(_) => continue,
                    None if same_arrival_group(h, c) => Class::Batch,
                    None => continue,
                }
            };
            let seq_gap = match (h.effective_stamp().and_then(|s| s.seq), c.effective_stamp().and_then(|s| s.seq)) {
                (Some(x), Some(y)) => x.abs_diff(y),
                _ => u32::MAX,
            };
            list.push(Candidate { heap: hi, class, delta, seq_gap });
        }
        list.sort_by_key(|c| (c.rank(), c.heap));
        candidates.push(list);
    }

    // 2. How many companions of each kind lean on each heap dump at each strength. A near match
    //    is promoted to Confirmed only when it is the single candidate of its kind.
    let mut strong_by: BTreeMap<(usize, DumpKind), usize> = BTreeMap::new();
    let mut near_by: BTreeMap<(usize, DumpKind), usize> = BTreeMap::new();
    for (ci, list) in candidates.iter().enumerate() {
        let kind = companions[ci].kind;
        for cand in list {
            match cand.class {
                Class::Stated | Class::Strong => *strong_by.entry((cand.heap, kind)).or_default() += 1,
                Class::Near => *near_by.entry((cand.heap, kind)).or_default() += 1,
                Class::Batch => {}
            }
        }
    }

    // 3. Pick one heap dump per companion and grade the link.
    let mut assigned: Vec<Assigned> = Vec::new();
    let mut orphan: Vec<usize> = Vec::new();
    for (ci, list) in candidates.iter().enumerate() {
        let c = companions[ci];
        let Some(best) = list.first().copied() else {
            orphan.push(ci);
            continue;
        };
        let h = heaps[best.heap];
        let tied = list.iter().filter(|x| x.rank() == best.rank()).count() > 1;
        let who = pid_phrase(h, c);
        let (grade, reason) = match best.class {
            Class::Stated => {
                let detail = match best.delta {
                    Some(0) => " Capture times match.".to_string(),
                    Some(d) => format!(" Capture times are {d} s apart."),
                    None => String::new(),
                };
                (Grade::Confirmed, format!("You confirmed this is the same event.{detail}"))
            }
            Class::Strong => {
                let reason = match best.delta {
                    Some(0) => format!("{who} and capture time match."),
                    Some(d) => format!("{who} matches; captured {d} s apart. System dumps are stamped first."),
                    None => format!("{who} matches."),
                };
                if tied {
                    (Grade::Tentative, format!("{reason} More than one heap dump matches equally — confirm which."))
                } else {
                    (Grade::Confirmed, reason)
                }
            }
            Class::Near => {
                let d = best.delta.unwrap_or(0);
                let only_heap = list.iter().filter(|x| x.class == Class::Near).count() == 1;
                let no_exact_rival = strong_by.get(&(best.heap, c.kind)).copied().unwrap_or(0) == 0;
                let only_companion = near_by.get(&(best.heap, c.kind)).copied().unwrap_or(0) == 1;
                if only_heap && no_exact_rival && only_companion {
                    (
                        Grade::Confirmed,
                        format!("{who} matches; captured {d} s apart; the only {} within {NEAR_WINDOW_SECS} s.", c.kind.noun()),
                    )
                } else {
                    (
                        Grade::Tentative,
                        format!("{who} matches; captured {d} s apart, with other candidates nearby. Confirm if this is the same event."),
                    )
                }
            }
            Class::Batch => {
                if list.iter().filter(|x| x.class == Class::Batch).count() > 1 {
                    orphan.push(ci);
                    continue;
                }
                (
                    Grade::Tentative,
                    "Arrived together, but the names carry no capture identity to compare. Confirm if this is the same event."
                        .to_string(),
                )
            }
        };
        assigned.push(Assigned { companion: ci, heap: best.heap, class: best.class, grade, reason, delta: best.delta });
    }

    // 4. Build one grouping per heap dump. One slot per kind; the best link takes it.
    let mut out: Vec<Grouping> = Vec::new();
    for (hi, h) in heaps.iter().enumerate() {
        let mut members = vec![Member {
            path: h.path.clone(),
            kind: h.kind,
            role: Role::Anchor,
            grade: Grade::Confirmed,
            reason: match h.kind {
                DumpKind::Hprof => "HPROF heap dump. Analysed on its own.".to_string(),
                _ => "Heap dump. Anchors this event.".to_string(),
            },
            delta_secs: None,
            stated: false,
        }];
        let mut mine: Vec<&Assigned> = assigned.iter().filter(|a| a.heap == hi).collect();
        mine.sort_by(|a, b| {
            let key = |x: &Assigned| (companions[x.companion].kind, x.grade, x.class, x.delta.unwrap_or(i64::MAX));
            key(a).cmp(&key(b)).then_with(|| companions[a.companion].path.cmp(&companions[b.companion].path))
        });
        let mut alternates = Vec::new();
        let mut taken: HashSet<DumpKind> = HashSet::new();
        for a in mine {
            let c = companions[a.companion];
            let member = Member {
                path: c.path.clone(),
                kind: c.kind,
                role: Role::Joined,
                grade: a.grade,
                reason: a.reason.clone(),
                delta_secs: a.delta,
                stated: a.class == Class::Stated,
            };
            if taken.insert(c.kind) {
                members.push(member);
            } else {
                alternates.push(Member {
                    role: Role::Alternate,
                    grade: Grade::Tentative,
                    reason: format!("{} Another {} is the closer match.", member.reason, c.kind.noun()),
                    ..member
                });
            }
        }
        members.extend(alternates);
        out.push(Grouping { anchor: h.path.clone(), heap: Some(h.path.clone()), stamp: h.effective_stamp(), members });
    }

    // 5. Companions with no heap dump yet find each other, so a javacore and a Snap that arrive
    //    before their PHD already show up as one waiting event.
    out.extend(group_orphans(orphan.iter().map(|&ci| companions[ci]).collect()));

    out.sort_by(|a, b| {
        let key = |g: &Grouping| g.stamp.map(|s| s.epoch).unwrap_or(i64::MAX);
        key(a).cmp(&key(b)).then_with(|| a.anchor.cmp(&b.anchor))
    });
    out
}

fn group_orphans(mut orphans: Vec<&FileIdentity>) -> Vec<Grouping> {
    // Anchor preference: the javacore knows the most about its event.
    let anchor_rank = |k: DumpKind| match k {
        DumpKind::Javacore => 0,
        DumpKind::Core => 1,
        _ => 2,
    };
    orphans.sort_by(|a, b| {
        let key = |f: &FileIdentity| {
            let s = f.effective_stamp();
            (s.is_none(), s.map(|s| s.pid), s.map(|s| s.epoch))
        };
        key(a).cmp(&key(b)).then_with(|| a.path.cmp(&b.path))
    });

    let mut clusters: Vec<Vec<&FileIdentity>> = Vec::new();
    for f in orphans {
        let joins = |cluster: &Vec<&FileIdentity>| -> bool {
            let first = cluster[0];
            if f.self_conflict() || first.self_conflict() {
                return false;
            }
            let (Some(a), Some(b)) = (first.effective_stamp(), f.effective_stamp()) else { return false };
            a.pid == b.pid
                && a.distance(&b) <= NEAR_WINDOW_SECS
                && cluster.iter().all(|m| matches!(verdict(m, f), Verdict::Open { .. }))
        };
        match clusters.last_mut() {
            Some(cluster) if joins(cluster) => cluster.push(f),
            _ => clusters.push(vec![f]),
        }
    }

    clusters
        .into_iter()
        .map(|mut cluster| {
            cluster.sort_by(|a, b| anchor_rank(a.kind).cmp(&anchor_rank(b.kind)).then_with(|| a.path.cmp(&b.path)));
            let anchor = cluster[0];
            let anchor_stamp = anchor.effective_stamp();
            let mut taken: HashSet<DumpKind> = HashSet::from([anchor.kind]);
            let mut members = vec![Member {
                path: anchor.path.clone(),
                kind: anchor.kind,
                role: Role::Anchor,
                grade: Grade::Confirmed,
                reason: if anchor.self_conflict() {
                    "Filename conflicts with the identity recorded inside the file. Kept apart.".to_string()
                } else {
                    "No heap dump for this event yet.".to_string()
                },
                delta_secs: None,
                stated: false,
            }];
            let mut alternates = Vec::new();
            for f in &cluster[1..] {
                let delta = anchor_stamp.zip(f.effective_stamp()).map(|(a, b)| a.distance(&b));
                let exact = delta == Some(0) || (delta.is_some() && (f.kind == DumpKind::Core || anchor.kind == DumpKind::Core));
                let who = pid_phrase(anchor, f);
                let member = Member {
                    path: f.path.clone(),
                    kind: f.kind,
                    role: Role::Joined,
                    grade: if exact { Grade::Confirmed } else { Grade::Tentative },
                    reason: match delta {
                        Some(0) => format!("{who} and capture time match."),
                        Some(d) => format!("{who} matches; captured {d} s apart."),
                        None => format!("{who} matches."),
                    },
                    delta_secs: delta,
                    stated: false,
                };
                if taken.insert(f.kind) {
                    members.push(member);
                } else {
                    alternates.push(Member { role: Role::Alternate, grade: Grade::Tentative, ..member });
                }
            }
            members.extend(alternates);
            Grouping { anchor: anchor.path.clone(), heap: None, stamp: anchor_stamp, members }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Arrival;

    fn file(name: &str) -> FileIdentity {
        let kind = DumpKind::from_name(name).expect("fixture name must classify");
        FileIdentity::new(format!("/dumps/{name}"), kind, Arrival::Arrived { batch: 1, at: 0 })
    }

    fn names(g: &Grouping) -> Vec<(String, Role, Grade)> {
        g.members.iter().map(|m| (m.path.file_name().unwrap().to_string_lossy().into_owned(), m.role, m.grade)).collect()
    }

    /// The public IBM Java 8 Liberty capture the workbench was verified on.
    fn ibm8() -> Vec<FileIdentity> {
        vec![
            file("core.20200804.025942.3576.0001.dmp"),
            file("heapdump.20200804.025944.3576.0002.phd"),
            file("javacore.20200804.025944.3576.0004.txt"),
            file("Snap.20200804.025944.3576.0006.trc"),
        ]
    }

    #[test]
    fn one_event_four_files() {
        let groups = group(&ibm8(), &Confirmations::default());
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        assert!(g.complete());
        assert_eq!(g.heap.as_deref(), Some(Path::new("/dumps/heapdump.20200804.025944.3576.0002.phd")));
        assert_eq!(g.usable(DumpKind::Core).unwrap().delta_secs, Some(2));
        assert_eq!(g.usable(DumpKind::Javacore).unwrap().delta_secs, Some(0));
        assert!(g.usable(DumpKind::Core).unwrap().reason.contains("PID 3576"));
    }

    #[test]
    fn arrival_order_does_not_matter() {
        let mut files = ibm8();
        let forward = group(&files, &Confirmations::default());
        files.reverse();
        assert_eq!(forward, group(&files, &Confirmations::default()));
        files.swap(0, 2);
        assert_eq!(forward, group(&files, &Confirmations::default()));
    }

    #[test]
    fn companions_wait_together_until_the_heap_dump_lands() {
        let mut files = vec![file("javacore.20200804.025944.3576.0004.txt"), file("Snap.20200804.025944.3576.0006.trc")];
        let groups = group(&files, &Confirmations::default());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].heap, None);
        assert_eq!(groups[0].members.len(), 2);
        assert_eq!(groups[0].members[0].kind, DumpKind::Javacore, "javacore anchors a heap-less event");

        files.push(file("heapdump.20200804.025944.3576.0002.phd"));
        let groups = group(&files, &Confirmations::default());
        assert_eq!(groups.len(), 1);
        assert!(groups[0].heap.is_some());
        assert!(groups[0].usable(DumpKind::Javacore).is_some());
        assert!(groups[0].usable(DumpKind::Snap).is_some());
    }

    #[test]
    fn two_processes_stay_apart() {
        let mut files = ibm8();
        files.extend([
            file("heapdump.20200804.025944.4001.0001.phd"),
            file("javacore.20200804.025944.4001.0002.txt"),
        ]);
        let groups = group(&files, &Confirmations::default());
        assert_eq!(groups.len(), 2);
        for g in &groups {
            let pid = g.stamp.unwrap().pid;
            assert!(g.members.iter().all(|m| Stamp::parse(&m.path.to_string_lossy()).unwrap().pid == pid));
        }
    }

    #[test]
    fn two_events_from_one_process_ten_seconds_apart() {
        // Back-to-back OutOfMemoryErrors: each event's files share a second.
        let files = vec![
            file("heapdump.20200804.030000.3576.0001.phd"),
            file("javacore.20200804.030000.3576.0002.txt"),
            file("heapdump.20200804.030010.3576.0003.phd"),
            file("javacore.20200804.030010.3576.0004.txt"),
        ];
        let groups = group(&files, &Confirmations::default());
        assert_eq!(groups.len(), 2);
        for g in &groups {
            let jc = g.usable(DumpKind::Javacore).expect("each event keeps its own javacore");
            assert_eq!(jc.delta_secs, Some(0));
            assert_eq!(g.members.len(), 2, "the exact match wins; the 10 s neighbour is not even an alternate");
        }
    }

    #[test]
    fn a_core_between_two_heap_dumps_goes_to_the_nearer() {
        let files = vec![
            file("heapdump.20200804.030000.3576.0002.phd"),
            file("core.20200804.030008.3576.0003.dmp"),
            file("heapdump.20200804.030010.3576.0004.phd"),
        ];
        let groups = group(&files, &Confirmations::default());
        let with_core: Vec<_> = groups.iter().filter(|g| g.member(DumpKind::Core).is_some()).collect();
        assert_eq!(with_core.len(), 1);
        assert_eq!(with_core[0].stamp.unwrap().time, 30010);
        assert_eq!(with_core[0].usable(DumpKind::Core).unwrap().delta_secs, Some(2));
    }

    #[test]
    fn a_lone_near_javacore_is_joined_and_says_why() {
        // A large heap: the javacore is written a few seconds after the PHD was stamped.
        let files = vec![file("heapdump.20200804.030000.3576.0001.phd"), file("javacore.20200804.030006.3576.0002.txt")];
        let groups = group(&files, &Confirmations::default());
        assert_eq!(groups.len(), 1);
        let jc = groups[0].usable(DumpKind::Javacore).unwrap();
        assert_eq!(jc.delta_secs, Some(6));
        assert!(jc.reason.contains("only javacore"), "{}", jc.reason);
    }

    #[test]
    fn two_near_javacores_are_tentative_until_confirmed() {
        let heap = file("heapdump.20200804.030000.3576.0001.phd");
        let (a, b) = (file("javacore.20200804.030004.3576.0002.txt"), file("javacore.20200804.030009.3576.0003.txt"));
        let files = vec![heap.clone(), a.clone(), b.clone()];
        let groups = group(&files, &Confirmations::default());
        assert_eq!(groups.len(), 1);
        assert!(groups[0].usable(DumpKind::Javacore).is_none(), "ambiguous: nothing is joined for address use");
        assert_eq!(names(&groups[0])[1], ("javacore.20200804.030004.3576.0002.txt".to_string(), Role::Joined, Grade::Tentative));
        assert_eq!(groups[0].members[2].role, Role::Alternate);

        let mut confirmations = Confirmations::default();
        confirmations.same.insert((heap.path.clone(), b.path.clone()));
        let groups = group(&files, &confirmations);
        let jc = groups[0].usable(DumpKind::Javacore).unwrap();
        assert_eq!(jc.path, b.path);
        assert!(jc.stated);
    }

    #[test]
    fn sixteen_seconds_is_a_different_event() {
        let files = vec![file("heapdump.20200804.030000.3576.0001.phd"), file("javacore.20200804.030016.3576.0002.txt")];
        let groups = group(&files, &Confirmations::default());
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn confirmation_overrides_time_but_never_a_pid() {
        let heap = file("heapdump.20200804.030000.3576.0001.phd");
        let late = file("javacore.20200804.031500.3576.0009.txt");
        let other = file("javacore.20200804.030000.9999.0002.txt");
        let mut confirmations = Confirmations::default();
        confirmations.same.insert((heap.path.clone(), late.path.clone()));
        confirmations.same.insert((heap.path.clone(), other.path.clone()));
        let groups = group(&[heap.clone(), late.clone(), other.clone()], &confirmations);
        let g = groups.iter().find(|g| g.heap.as_ref() == Some(&heap.path)).unwrap();
        assert_eq!(g.usable(DumpKind::Javacore).unwrap().path, late.path);
        assert!(!g.contains(&other.path), "a PID contradiction cannot be confirmed away");
    }

    #[test]
    fn embedded_identity_beats_a_renamed_file() {
        let heap = file("heapdump.20200804.025944.3576.0002.phd");
        let mut jc = FileIdentity::new("/dumps/server1-threads.txt", DumpKind::Javacore, Arrival::Arrived { batch: 1, at: 0 });
        jc.internal = Stamp::parse("/opt/was/javacore.20200804.025944.3576.0004.txt");
        jc.pid = Some(3576);
        let groups = group(&[heap, jc], &Confirmations::default());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].usable(DumpKind::Javacore).unwrap().delta_secs, Some(0));
    }

    #[test]
    fn a_file_that_contradicts_itself_is_kept_apart() {
        let heap = file("heapdump.20200804.025944.3576.0002.phd");
        let mut jc = file("javacore.20200804.025944.3576.0004.txt");
        jc.internal = Stamp::parse("javacore.20200801.111111.3576.0001.txt");
        let groups = group(&[heap, jc.clone()], &Confirmations::default());
        assert_eq!(groups.len(), 2);
        let lone = groups.iter().find(|g| g.anchor == jc.path).unwrap();
        assert!(lone.members[0].reason.contains("conflicts"));
    }

    #[test]
    fn build_and_width_contradictions_block_a_join() {
        let mut heap = file("heapdump.20200804.025944.3576.0002.phd");
        heap.build = Some("JRE 1.8.0 Linux amd64-64 (build 8.0.6.11)".into());
        heap.pointer_bytes = Some(8);
        let mut jc = file("javacore.20200804.025944.3576.0004.txt");
        jc.build = Some("JRE 1.8.0  Linux amd64-64   (build 8.0.6.11)".into());
        assert_eq!(group(&[heap.clone(), jc.clone()], &Confirmations::default()).len(), 1, "whitespace is not a difference");
        jc.build = Some("JRE 1.8.0 Linux amd64-64 (build 8.0.5.40)".into());
        assert_eq!(group(&[heap.clone(), jc.clone()], &Confirmations::default()).len(), 2);
        jc.build = None;
        let mut snap = file("Snap.20200804.025944.3576.0006.trc");
        snap.pointer_bytes = Some(4);
        assert_eq!(group(&[heap, snap], &Confirmations::default()).len(), 2);
    }

    #[test]
    fn unstamped_files_dropped_together_are_only_tentative() {
        let heap = FileIdentity::new("/dumps/renamed.phd", DumpKind::Phd, Arrival::Arrived { batch: 7, at: 0 });
        let jc = FileIdentity::new("/dumps/threads.txt", DumpKind::Javacore, Arrival::Arrived { batch: 7, at: 0 });
        let later = FileIdentity::new("/dumps/other.txt", DumpKind::Javacore, Arrival::Arrived { batch: 8, at: 0 });
        let groups = group(&[heap.clone(), jc.clone(), later.clone()], &Confirmations::default());
        let g = groups.iter().find(|g| g.heap.is_some()).unwrap();
        assert_eq!(g.member(DumpKind::Javacore).unwrap().path, jc.path);
        assert!(g.usable(DumpKind::Javacore).is_none());
        assert!(groups.iter().any(|g| g.anchor == later.path), "a different batch is not grouped at all");
    }

    #[test]
    fn hprof_stands_alone() {
        let files = vec![
            FileIdentity::new("/dumps/app.hprof", DumpKind::Hprof, Arrival::Arrived { batch: 1, at: 0 }),
            FileIdentity::new("/dumps/threads.txt", DumpKind::Javacore, Arrival::Arrived { batch: 1, at: 0 }),
        ];
        let groups = group(&files, &Confirmations::default());
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().any(|g| g.members.len() == 1 && g.members[0].kind == DumpKind::Hprof));
    }

    #[test]
    fn user_can_split_a_pair() {
        let files = ibm8();
        let mut confirmations = Confirmations::default();
        confirmations.apart.insert((files[1].path.clone(), files[2].path.clone()));
        let groups = group(&files, &confirmations);
        assert_eq!(groups.len(), 2);
        let main = groups.iter().find(|g| g.heap.is_some()).unwrap();
        assert!(main.member(DumpKind::Javacore).is_none());
        assert!(main.usable(DumpKind::Snap).is_some());
    }
}
