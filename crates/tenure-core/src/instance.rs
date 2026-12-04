//! Dump instances over time: stable identity, revisions, and the settle timer.
//!
//! [`Associator`] wraps the pure [`group`](crate::associate::group) function with the state that
//! must survive regrouping: which instance is which (so a selection in the interface does not
//! jump when a companion arrives), what the user confirmed, and whether an instance has been
//! quiet long enough to start a run.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::associate::{group, Confirmations, Grouping, Role, NEAR_WINDOW_SECS};
use crate::run::{Companion, RunInputs};
use crate::{DumpKind, FileIdentity, Millis};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct InstanceId(pub u64);

/// Where an instance is on the way to a run. Job state (queued, running, ready) is the
/// engine's; this is only about the inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Found at startup. Listed, not started.
    Discovered,
    /// Has companions but no heap source yet.
    WaitingForHeap,
    /// Has a heap source and something new; waiting for the folder to go quiet.
    Gathering,
    /// Inputs have been quiet for the settle time. A run for this revision was announced.
    Settled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstanceView {
    pub id: InstanceId,
    pub grouping: Grouping,
    pub phase: Phase,
    /// Bumped whenever the set of files a run would read changes.
    pub revision: u32,
    /// When the run inputs last changed.
    pub changed_at: Millis,
    /// The event in the JVM's words, from the javacore (`1TISIGINFO`), when known.
    pub event: Option<String>,
    pub build: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InstanceEvent {
    Added(InstanceId),
    /// Members, grades or phase changed.
    Changed(InstanceId),
    Removed(InstanceId),
    /// The instance is ready for a run with the inputs of `revision`. Emitted once per revision.
    Settled { id: InstanceId, revision: u32 },
}

struct Slot {
    view: InstanceView,
    signature: u64,
    /// The user asked for a run; treat like an arrival.
    requested: bool,
    announced: Option<u32>,
}

pub struct Associator {
    files: BTreeMap<PathBuf, FileIdentity>,
    confirmations: Confirmations,
    slots: Vec<Slot>,
    next_id: u64,
    settle_ms: Millis,
    autostart: bool,
}

impl Associator {
    pub fn new(settle_ms: Millis, autostart: bool) -> Self {
        Associator { files: BTreeMap::new(), confirmations: Confirmations::default(), slots: Vec::new(), next_id: 1, settle_ms, autostart }
    }

    pub fn set_policy(&mut self, settle_ms: Millis, autostart: bool) {
        self.settle_ms = settle_ms;
        self.autostart = autostart;
    }

    /// A file became stable, or its identity was refined.
    pub fn upsert(&mut self, identity: FileIdentity, now: Millis) -> Vec<InstanceEvent> {
        // A re-probe of a file we already know must not turn an arrival back into "existing".
        let identity = match self.files.get(&identity.path) {
            Some(old) if old.arrived() && !identity.arrived() => FileIdentity { arrival: old.arrival, ..identity },
            _ => identity,
        };
        self.files.insert(identity.path.clone(), identity);
        self.regroup(now)
    }

    pub fn remove(&mut self, path: &Path, now: Millis) -> Vec<InstanceEvent> {
        if self.files.remove(path).is_none() {
            return Vec::new();
        }
        self.confirmations.same.retain(|(h, c)| h != path && c != path);
        self.confirmations.apart.retain(|(h, c)| h != path && c != path);
        self.regroup(now)
    }

    /// Forget everything (the watched folder changed).
    pub fn clear(&mut self) -> Vec<InstanceEvent> {
        self.files.clear();
        self.confirmations = Confirmations::default();
        self.slots.drain(..).map(|s| InstanceEvent::Removed(s.view.id)).collect()
    }

    /// "Same event": join `companion` to `heap` regardless of time distance.
    pub fn confirm_same(&mut self, heap: &Path, companion: &Path, now: Millis) -> Vec<InstanceEvent> {
        let pair = (heap.to_path_buf(), companion.to_path_buf());
        self.confirmations.apart.remove(&pair);
        self.confirmations.same.insert(pair);
        self.regroup(now)
    }

    /// "Not the same event": never join this pair.
    pub fn set_apart(&mut self, heap: &Path, companion: &Path, now: Millis) -> Vec<InstanceEvent> {
        let pair = (heap.to_path_buf(), companion.to_path_buf());
        self.confirmations.same.remove(&pair);
        self.confirmations.apart.insert(pair);
        self.regroup(now)
    }

    /// The user clicked Analyze (or Re-run). The instance settles on the next tick.
    pub fn request_run(&mut self, id: InstanceId, now: Millis) -> Vec<InstanceEvent> {
        let Some(slot) = self.slots.iter_mut().find(|s| s.view.id == id) else { return Vec::new() };
        slot.requested = true;
        slot.announced = None;
        // Asked for explicitly: no reason to wait out the quiet period.
        slot.view.changed_at = now.saturating_sub(self.settle_ms);
        self.tick(now)
    }

    /// Advance the settle timers. Call when [`next_deadline`](Self::next_deadline) passes.
    pub fn tick(&mut self, now: Millis) -> Vec<InstanceEvent> {
        let mut events = Vec::new();
        for slot in &mut self.slots {
            let phase = Self::phase_of(slot, &self.files, self.autostart);
            let due = phase == Phase::Gathering
                && (slot.requested
                    || slot.view.grouping.complete()
                    || Self::heap_kind(&slot.view.grouping, &self.files) == Some(DumpKind::Hprof)
                    || now.saturating_sub(slot.view.changed_at) >= self.settle_ms);
            let next = if due { Phase::Settled } else { phase };
            if due && slot.announced != Some(slot.view.revision) {
                slot.announced = Some(slot.view.revision);
                slot.requested = false;
                events.push(InstanceEvent::Settled { id: slot.view.id, revision: slot.view.revision });
            }
            if slot.view.phase != next {
                slot.view.phase = next;
                events.push(InstanceEvent::Changed(slot.view.id));
            }
        }
        events
    }

    /// The earliest time at which [`tick`](Self::tick) could have something to say.
    pub fn next_deadline(&self) -> Option<Millis> {
        self.slots
            .iter()
            .filter(|s| s.view.phase == Phase::Gathering)
            .map(|s| s.view.changed_at + self.settle_ms)
            .min()
    }

    pub fn instances(&self) -> impl Iterator<Item = &InstanceView> {
        self.slots.iter().map(|s| &s.view)
    }

    pub fn instance(&self, id: InstanceId) -> Option<&InstanceView> {
        self.slots.iter().find(|s| s.view.id == id).map(|s| &s.view)
    }

    pub fn file(&self, path: &Path) -> Option<&FileIdentity> {
        self.files.get(path)
    }

    pub fn instance_of(&self, path: &Path) -> Option<InstanceId> {
        self.slots.iter().find(|s| s.view.grouping.contains(path)).map(|s| s.view.id)
    }

    /// The files a run for this instance should read, or `None` while there is no heap source.
    pub fn run_inputs(&self, id: InstanceId) -> Option<RunInputs> {
        let g = &self.instance(id)?.grouping;
        let heap = g.heap.clone()?;
        let heap_kind = self.files.get(&heap)?.kind;
        let companion = |kind: DumpKind| {
            g.usable(kind).map(|m| Companion {
                path: m.path.clone(),
                stated: m.stated,
                tolerance_secs: match m.delta_secs {
                    Some(0) | None => 0,
                    Some(_) => NEAR_WINDOW_SECS,
                },
            })
        };
        Some(RunInputs {
            heap,
            heap_kind,
            javacore: companion(DumpKind::Javacore),
            snap: companion(DumpKind::Snap),
            core: companion(DumpKind::Core),
        })
    }

    fn heap_kind(g: &Grouping, files: &BTreeMap<PathBuf, FileIdentity>) -> Option<DumpKind> {
        g.heap.as_ref().and_then(|p| files.get(p)).map(|f| f.kind)
    }

    /// Phase from inputs alone, ignoring whether Settled was already announced.
    fn phase_of(slot: &Slot, files: &BTreeMap<PathBuf, FileIdentity>, autostart: bool) -> Phase {
        let g = &slot.view.grouping;
        if g.heap.is_none() {
            return Phase::WaitingForHeap;
        }
        if slot.announced == Some(slot.view.revision) {
            return Phase::Settled;
        }
        // Armed by a file that arrived while watching and that the run would actually read.
        let arrived = g
            .members
            .iter()
            .filter(|m| m.role == Role::Anchor || m.usable())
            .any(|m| files.get(&m.path).is_some_and(|f| f.arrived()));
        if slot.requested || (autostart && arrived) {
            Phase::Gathering
        } else {
            Phase::Discovered
        }
    }

    /// What a run would read. Tentative members and alternates do not count: learning about a
    /// file we will not use must not restart anything.
    fn signature(g: &Grouping, files: &BTreeMap<PathBuf, FileIdentity>) -> u64 {
        let mut h = DefaultHasher::new();
        for m in g.members.iter().filter(|m| m.role == Role::Anchor || m.usable()) {
            m.path.hash(&mut h);
            m.stated.hash(&mut h);
            if let Some(f) = files.get(&m.path) {
                (f.size, f.modified).hash(&mut h);
            }
        }
        g.heap.is_some().hash(&mut h);
        h.finish()
    }

    fn regroup(&mut self, now: Millis) -> Vec<InstanceEvent> {
        let files: Vec<FileIdentity> = self.files.values().cloned().collect();
        let groupings = group(&files, &self.confirmations);

        // Keep identities stable: a new grouping inherits the old instance that shares its
        // anchor, else the one it shares the most members with.
        let mut owner: HashMap<&Path, usize> = HashMap::new();
        for (i, slot) in self.slots.iter().enumerate() {
            for m in &slot.view.grouping.members {
                owner.insert(m.path.as_path(), i);
            }
        }
        let mut claimed: HashSet<usize> = HashSet::new();
        let mut inherit: Vec<Option<usize>> = vec![None; groupings.len()];
        // Pass 1: exact anchor matches claim first so they cannot be stolen.
        for (gi, g) in groupings.iter().enumerate() {
            if let Some(i) = self.slots.iter().position(|s| s.view.grouping.anchor == g.anchor) {
                if claimed.insert(i) {
                    inherit[gi] = Some(i);
                }
            }
        }
        // Pass 2: a heap-less instance that just gained its heap dump keeps its identity.
        for (gi, g) in groupings.iter().enumerate() {
            if inherit[gi].is_some() {
                continue;
            }
            let mut votes: BTreeMap<usize, usize> = BTreeMap::new();
            for m in &g.members {
                if let Some(&i) = owner.get(m.path.as_path()) {
                    if !claimed.contains(&i) {
                        *votes.entry(i).or_default() += 1;
                    }
                }
            }
            if let Some((&i, _)) = votes.iter().max_by_key(|(i, n)| (**n, std::cmp::Reverse(**i))) {
                claimed.insert(i);
                inherit[gi] = Some(i);
            }
        }
        drop(owner);

        let mut events = Vec::new();
        let mut old: Vec<Option<Slot>> = std::mem::take(&mut self.slots).into_iter().map(Some).collect();
        let mut slots = Vec::with_capacity(groupings.len());
        for (gi, grouping) in groupings.into_iter().enumerate() {
            let signature = Self::signature(&grouping, &self.files);
            let event = grouping.members.iter().find_map(|m| self.files.get(&m.path).and_then(|f| f.event.clone()));
            let build = grouping.members.iter().find_map(|m| self.files.get(&m.path).and_then(|f| f.build.clone()));
            let slot = match inherit[gi].and_then(|i| old[i].take()) {
                Some(mut slot) => {
                    let mut changed = slot.view.grouping != grouping || slot.view.event != event || slot.view.build != build;
                    if slot.signature != signature {
                        slot.signature = signature;
                        slot.view.revision += 1;
                        slot.view.changed_at = now;
                        changed = true;
                    }
                    slot.view.grouping = grouping;
                    slot.view.event = event;
                    slot.view.build = build;
                    if changed {
                        events.push(InstanceEvent::Changed(slot.view.id));
                    }
                    slot
                }
                None => {
                    let id = InstanceId(self.next_id);
                    self.next_id += 1;
                    events.push(InstanceEvent::Added(id));
                    Slot {
                        view: InstanceView { id, grouping, phase: Phase::Discovered, revision: 1, changed_at: now, event, build },
                        signature,
                        requested: false,
                        announced: None,
                    }
                }
            };
            slots.push(slot);
        }
        events.extend(old.into_iter().flatten().map(|s| InstanceEvent::Removed(s.view.id)));
        self.slots = slots;

        // Refresh phases; announce anything that is already due (complete sets, HPROF).
        for slot in &mut self.slots {
            let phase = Self::phase_of(slot, &self.files, self.autostart);
            if slot.view.phase != phase {
                slot.view.phase = phase;
                let e = InstanceEvent::Changed(slot.view.id);
                if !events.contains(&e) && !events.contains(&InstanceEvent::Added(slot.view.id)) {
                    events.push(e);
                }
            }
        }
        let mut ticked = self.tick(now);
        ticked.retain(|e| !events.contains(e));
        events.extend(ticked);
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Arrival;

    fn arrived(name: &str, at: Millis) -> FileIdentity {
        FileIdentity::new(format!("/dumps/{name}"), DumpKind::from_name(name).unwrap(), Arrival::Arrived { batch: 1, at })
    }
    fn existing(name: &str) -> FileIdentity {
        FileIdentity::new(format!("/dumps/{name}"), DumpKind::from_name(name).unwrap(), Arrival::Existing)
    }
    fn settled(events: &[InstanceEvent]) -> Vec<(InstanceId, u32)> {
        events.iter().filter_map(|e| if let InstanceEvent::Settled { id, revision } = e { Some((*id, *revision)) } else { None }).collect()
    }

    const PHD: &str = "heapdump.20200804.025944.3576.0002.phd";
    const JC: &str = "javacore.20200804.025944.3576.0004.txt";
    const SNAP: &str = "Snap.20200804.025944.3576.0006.trc";
    const CORE: &str = "core.20200804.025942.3576.0001.dmp";

    #[test]
    fn a_dropped_heap_dump_waits_for_quiet_then_settles_once() {
        let mut a = Associator::new(3000, true);
        let e = a.upsert(arrived(PHD, 0), 0);
        let id = match e[0] {
            InstanceEvent::Added(id) => id,
            _ => panic!("{e:?}"),
        };
        assert_eq!(a.instance(id).unwrap().phase, Phase::Gathering);
        assert_eq!(a.next_deadline(), Some(3000));
        assert!(settled(&a.tick(2999)).is_empty());
        assert_eq!(settled(&a.tick(3000)), vec![(id, 1)]);
        assert!(settled(&a.tick(9000)).is_empty(), "announced once per revision");
        assert_eq!(a.instance(id).unwrap().phase, Phase::Settled);
        assert_eq!(a.next_deadline(), None);
    }

    #[test]
    fn each_companion_restarts_the_quiet_period() {
        let mut a = Associator::new(3000, true);
        a.upsert(arrived(PHD, 0), 0);
        let e = a.upsert(arrived(JC, 2000), 2000);
        assert!(settled(&e).is_empty());
        assert!(settled(&a.tick(3500)).is_empty(), "the javacore arrived 1.5 s ago");
        let s = settled(&a.tick(5000));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1, 2, "revision 2 includes the javacore");
    }

    #[test]
    fn a_complete_set_starts_immediately() {
        let mut a = Associator::new(3000, true);
        a.upsert(arrived(CORE, 0), 0);
        a.upsert(arrived(JC, 10), 10);
        a.upsert(arrived(SNAP, 20), 20);
        assert_eq!(a.instances().count(), 1);
        assert_eq!(a.instances().next().unwrap().phase, Phase::WaitingForHeap);
        let id = a.instances().next().unwrap().id;
        let e = a.upsert(arrived(PHD, 30), 30);
        assert_eq!(a.instances().count(), 1);
        assert_eq!(a.instances().next().unwrap().id, id, "gaining a heap dump keeps the instance identity");
        assert_eq!(settled(&e).len(), 1, "all four present: no reason to wait");
        let inputs = a.run_inputs(id).unwrap();
        assert_eq!(inputs.heap_kind, DumpKind::Phd);
        assert_eq!(inputs.core.unwrap().tolerance_secs, NEAR_WINDOW_SECS);
        assert_eq!(inputs.javacore.unwrap().tolerance_secs, 0);
    }

    #[test]
    fn existing_files_are_listed_not_started() {
        let mut a = Associator::new(3000, true);
        a.upsert(existing(PHD), 0);
        a.upsert(existing(JC), 0);
        assert!(settled(&a.tick(60_000)).is_empty());
        let id = a.instances().next().unwrap().id;
        assert_eq!(a.instance(id).unwrap().phase, Phase::Discovered);
        assert_eq!(a.next_deadline(), None);

        // One click starts it, without waiting out the quiet period.
        assert_eq!(settled(&a.request_run(id, 60_001)), vec![(id, a.instance(id).unwrap().revision)]);
    }

    #[test]
    fn a_late_companion_arms_a_discovered_instance() {
        let mut a = Associator::new(3000, true);
        a.upsert(existing(PHD), 0);
        let id = a.instances().next().unwrap().id;
        a.upsert(arrived(JC, 100), 100);
        assert_eq!(a.instance(id).unwrap().phase, Phase::Gathering);
        assert_eq!(settled(&a.tick(3100)).len(), 1);
    }

    #[test]
    fn a_late_companion_after_a_run_announces_a_new_revision() {
        let mut a = Associator::new(3000, true);
        a.upsert(arrived(PHD, 0), 0);
        let id = a.instances().next().unwrap().id;
        assert_eq!(settled(&a.tick(3000)), vec![(id, 1)]);
        a.upsert(arrived(CORE, 60_000), 60_000);
        assert_eq!(a.instance(id).unwrap().phase, Phase::Gathering);
        assert_eq!(settled(&a.tick(63_000)), vec![(id, 2)]);
    }

    #[test]
    fn learning_about_an_unusable_file_does_not_restart_anything() {
        let mut a = Associator::new(3000, true);
        a.upsert(arrived("heapdump.20200804.030000.3576.0001.phd", 0), 0);
        let id = a.instances().next().unwrap().id;
        a.tick(3000);
        // Two near javacores are ambiguous: tentative, so the run inputs are unchanged.
        a.upsert(arrived("javacore.20200804.030004.3576.0002.txt", 10_000), 10_000);
        a.upsert(arrived("javacore.20200804.030009.3576.0003.txt", 10_001), 10_001);
        let view = a.instance(id).unwrap();
        assert_eq!(view.grouping.members.len(), 3);
        // The first javacore was briefly the only candidate (revision 2); the second made both
        // tentative again, which returns the inputs to the heap dump alone (revision 3).
        assert!(a.run_inputs(id).unwrap().javacore.is_none());
        let before = view.revision;
        a.upsert(arrived("javacore.20200804.030012.3576.0005.txt", 10_002), 10_002);
        assert_eq!(a.instance(id).unwrap().revision, before);
    }

    #[test]
    fn autostart_off_never_announces_on_its_own() {
        let mut a = Associator::new(3000, false);
        a.upsert(arrived(PHD, 0), 0);
        assert!(settled(&a.tick(10_000)).is_empty());
        let id = a.instances().next().unwrap().id;
        assert_eq!(a.instance(id).unwrap().phase, Phase::Discovered);
        assert_eq!(settled(&a.request_run(id, 10_001)).len(), 1);
    }

    #[test]
    fn removing_the_heap_dump_keeps_the_companions_waiting() {
        let mut a = Associator::new(3000, true);
        a.upsert(arrived(PHD, 0), 0);
        a.upsert(arrived(JC, 0), 0);
        let id = a.instances().next().unwrap().id;
        a.remove(Path::new(&format!("/dumps/{PHD}")), 100);
        assert_eq!(a.instances().count(), 1);
        let view = a.instances().next().unwrap();
        assert_eq!(view.id, id);
        assert_eq!(view.phase, Phase::WaitingForHeap);
        assert!(a.run_inputs(id).is_none());
    }

    #[test]
    fn an_hprof_goes_straight_through() {
        let mut a = Associator::new(3000, true);
        let e = a.upsert(FileIdentity::new("/dumps/app.hprof", DumpKind::Hprof, Arrival::Arrived { batch: 1, at: 0 }), 0);
        assert_eq!(settled(&e).len(), 1);
    }
}
