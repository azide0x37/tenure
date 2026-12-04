use serde::{Deserialize, Serialize};

/// The role a file plays in a dump event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DumpKind {
    /// IBM / OpenJ9 portable heap dump.
    Phd,
    /// Binary HPROF. Analysed directly; never has companions.
    Hprof,
    /// Javacore (javadump) text report.
    Javacore,
    /// Snap trace (binary UTTH or formatted text).
    Snap,
    /// System dump: ELF core, AIX process core, z/OS DR1/DR2.
    Core,
}

impl DumpKind {
    /// The four marks shown on every instance row, in display order.
    pub const MARKS: [DumpKind; 4] = [DumpKind::Phd, DumpKind::Javacore, DumpKind::Core, DumpKind::Snap];

    /// A heap source anchors an instance; everything else is a companion.
    pub fn is_heap(self) -> bool {
        matches!(self, DumpKind::Phd | DumpKind::Hprof)
    }

    pub fn is_companion(self) -> bool {
        !self.is_heap()
    }

    /// Short label for chips and tooltips.
    pub fn label(self) -> &'static str {
        match self {
            DumpKind::Phd => "Heap dump",
            DumpKind::Hprof => "HPROF",
            DumpKind::Javacore => "Javacore",
            DumpKind::Snap => "Snap trace",
            DumpKind::Core => "System core",
        }
    }

    /// Lower-case noun used inside sentences ("only core in window").
    pub fn noun(self) -> &'static str {
        match self {
            DumpKind::Phd => "heap dump",
            DumpKind::Hprof => "HPROF",
            DumpKind::Javacore => "javacore",
            DumpKind::Snap => "Snap trace",
            DumpKind::Core => "system core",
        }
    }

    /// Filename-only guess, used when the bytes are inconclusive (plain text, unknown binary).
    /// Port of `classifyName` in the workbench's `formats.js`.
    pub fn from_name(name: &str) -> Option<DumpKind> {
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
        let n = base.strip_suffix(".gz").or_else(|| base.strip_suffix(".gzip")).unwrap_or(&base);
        let starts_tagged = |prefix: &str| {
            n.strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(['.', '_']) || rest.starts_with(|c: char| c.is_ascii_digit()))
        };
        if n.ends_with(".phd") || n.starts_with("heapdump.") {
            return Some(DumpKind::Phd);
        }
        if n.ends_with(".hprof") {
            return Some(DumpKind::Hprof);
        }
        if starts_tagged("javacore") || starts_tagged("javadump") || n.ends_with(".javacore") {
            return Some(DumpKind::Javacore);
        }
        if starts_tagged("snap") || n.ends_with(".trc") || n.ends_with(".snap") {
            return Some(DumpKind::Snap);
        }
        let core_prefix = ["core", "systemdump", "tdump"].iter().any(|p| n == *p || starts_tagged(p));
        if core_prefix
            || [".core", ".dmp", ".elf", ".dump"].iter().any(|s| n.ends_with(s))
            || n.contains(".tdump.")
        {
            return Some(DumpKind::Core);
        }
        if n.ends_with(".txt") {
            return Some(DumpKind::Javacore);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_a_real_event() {
        assert_eq!(DumpKind::from_name("heapdump.20200804.025944.3576.0002.phd"), Some(DumpKind::Phd));
        assert_eq!(DumpKind::from_name("javacore.20200804.025944.3576.0004.txt"), Some(DumpKind::Javacore));
        assert_eq!(DumpKind::from_name("Snap.20200804.025944.3576.0006.trc"), Some(DumpKind::Snap));
        assert_eq!(DumpKind::from_name("core.20200804.025942.3576.0001.dmp"), Some(DumpKind::Core));
        assert_eq!(DumpKind::from_name(r"C:\Dumps\heapdump.20261204.101333.82225.0001.phd.gz"), Some(DumpKind::Phd));
        assert_eq!(DumpKind::from_name("notes.md"), None);
        assert_eq!(DumpKind::from_name("corelib.jar"), None);
        assert_eq!(DumpKind::from_name("server.txt"), Some(DumpKind::Javacore));
    }
}
