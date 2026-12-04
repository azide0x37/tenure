//! System cores as address spaces: ELF, AIX and z/OS. Port of `work/browser-src/platforms.js`
//! (`memoryMap`, `aixCore`, `zosCore`) and `readCore` (`companions.js`).
//!
//! A core is never loaded: the file is memory-mapped through [`Input`] and every read goes
//! through the address → file offset map built from its program headers (or AIX tables, or
//! z/OS page records). Cores are routinely truncated or damaged, so every offset and length is
//! checked; an address that is not backed by the file reads as `None`, never as a panic.
//!
//! The workbench paged the file through a small cache of 64 KiB blocks; here the mapping is the
//! cache. Everything else (segment order, which segment wins where two overlap, the order in
//! which DDR discovery scans memory, the z/OS address space choice and all messages) follows
//! the original.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::ddr::{read_ddr, Ddr};
use crate::error::{CaptureError, Result};
use crate::input::{read_uint, sign_extend, Input};
use crate::phd::Phd;
use crate::sniff::SigKind;
use crate::text::variable_records;

/// One file-backed range of the address space: `[addr, end)` is stored at file offset `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub addr: u64,
    pub end: u64,
    pub off: u64,
}

/// A system core whose layout was understood (`supported:true` in the workbench).
pub struct Core {
    input: Input,
    pub name: String,
    /// `ELF`, `AIX core` or `z/OS DR dump`.
    pub format: &'static str,
    /// Pointer width in bytes.
    pub width: u8,
    pub little_endian: bool,
    /// ELF `e_machine` as a number, `POWER` or `s390`.
    pub machine: String,
    /// PID from the ELF `NT_PRSTATUS` note (64-bit ELF on x86-64, aarch64, POWER); 0 otherwise.
    pub os_pid: u64,
    /// Segments the file ends before (or AIX tables cut short).
    pub truncated: u64,
    /// z/OS address space the JVM was found in.
    pub asid: Option<u32>,
    /// Non-empty segments sorted by start address (a stable sort, as the workbench's).
    spans: Vec<Segment>,
    /// Running maximum of `spans[..=i].end`, for the backwards scan in [`Core::locate`].
    ends: Vec<u64>,
    /// The JVM found in this memory, when J9RAS and its DDR blob were verified.
    pub ddr: Option<Ddr>,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("name", &self.name)
            .field("format", &self.format)
            .field("width", &self.width)
            .field("segments", &self.spans.len())
            .field("pid", &self.pid())
            .finish()
    }
}

/// What reading a core produced.
#[derive(Debug)]
pub enum CoreFile {
    Supported(Box<Core>),
    /// A recognised container whose JVM could not be placed (z/OS with several candidate
    /// address spaces). `detail` is the workbench's sentence.
    Unsupported { name: String, detail: String },
}

/// Facts the core memory map is built with (`info` in `memoryMap`).
struct Info {
    format: &'static str,
    width: u8,
    little_endian: bool,
    machine: String,
    os_pid: u64,
    truncated: u64,
    asid: Option<u32>,
}

impl Core {
    /// `memoryMap`: index the segments, then look for the JVM in them.
    fn map(input: Input, segments: Vec<Segment>, info: Info) -> Core {
        let mut spans: Vec<Segment> = segments.into_iter().filter(|s| s.end > s.addr).collect();
        spans.sort_by_key(|s| s.addr);
        let mut ends = Vec::with_capacity(spans.len());
        let mut last = 0u64;
        for s in &spans {
            last = last.max(s.end);
            ends.push(last);
        }
        let mut core = Core {
            name: input.name().to_string(),
            input,
            format: info.format,
            width: info.width,
            little_endian: info.little_endian,
            machine: info.machine,
            os_pid: info.os_pid,
            truncated: info.truncated,
            asid: info.asid,
            spans,
            ends,
            ddr: None,
        };
        core.ddr = read_ddr(&core);
        core
    }

    /// PID recorded by the JVM itself (`J9RAS.pid`); 0 when no JVM was verified.
    pub fn pid(&self) -> u64 {
        self.ddr.as_ref().map_or(0, |d| d.pid)
    }

    /// Number of file-backed segments (`loads`).
    pub fn segments(&self) -> usize {
        self.spans.len()
    }

    /// Segments sorted by address.
    pub fn spans(&self) -> &[Segment] {
        &self.spans
    }

    /// Size of the core file.
    pub fn file_len(&self) -> u64 {
        self.input.len()
    }

    /// `n` bytes of the file at `off` (`bytes`), or `None` past its end.
    pub fn raw(&self, off: u64, n: u64) -> Option<&[u8]> {
        self.input.at(off, n).ok()
    }

    /// The segment holding `addr`: its file offset for `addr` and how many bytes (up to `max`)
    /// follow in the same segment. Where segments overlap, the one starting last wins.
    pub fn locate(&self, addr: u64, max: u64) -> Option<(u64, u64)> {
        // First span starting after `addr`.
        let lo = self.spans.partition_point(|s| s.addr <= addr);
        let mut i = lo;
        while i > 0 && self.ends[i - 1] > addr {
            i -= 1;
            let s = &self.spans[i];
            if s.end <= addr {
                continue;
            }
            let length = (s.end - addr).min(max);
            return Some((s.off + (addr - s.addr), length));
        }
        None
    }

    /// Visit the file pieces of `[addr, addr + n)` in order; `false` when any byte is not
    /// file-backed (`parts`).
    fn parts(&self, mut addr: u64, n: u64, mut visit: impl FnMut(u64, u64)) -> bool {
        let mut left = n;
        while left > 0 {
            match self.locate(addr, left) {
                Some((off, len)) if len > 0 => {
                    visit(off, len);
                    let Some(next) = addr.checked_add(len) else { return left == len };
                    addr = next;
                    left -= len;
                }
                _ => return false,
            }
        }
        true
    }

    /// Whether every byte of `[addr, addr + n)` is in the file (`contains`).
    pub fn contains(&self, addr: u64, n: u64) -> bool {
        self.parts(addr, n, |_, _| {})
    }

    /// `n` bytes of memory at `addr`, or `None` when any of them is not file-backed. Bytes
    /// within one segment are borrowed from the mapping.
    pub fn read(&self, addr: u64, n: u64) -> Option<Cow<'_, [u8]>> {
        if n == 0 {
            return Some(Cow::Borrowed(&[]));
        }
        let (off, len) = self.locate(addr, n)?;
        if len == n {
            return self.raw(off, n).map(Cow::Borrowed);
        }
        if !self.contains(addr, n) {
            return None;
        }
        let mut bytes = Vec::with_capacity(usize::try_from(n).ok()?);
        let mut ok = true;
        self.parts(addr, n, |off, len| match self.raw(off, len) {
            Some(b) if ok => bytes.extend_from_slice(b),
            _ => ok = false,
        });
        ok.then_some(Cow::Owned(bytes))
    }

    /// Fill `buf` from memory at `addr`; `false` when any byte is not file-backed.
    pub fn read_into(&self, addr: u64, buf: &mut [u8]) -> bool {
        let n = buf.len() as u64;
        if n == 0 {
            return true;
        }
        if !self.contains(addr, n) {
            return false;
        }
        let mut at = 0usize;
        let mut ok = true;
        self.parts(addr, n, |off, len| match self.raw(off, len) {
            Some(b) if ok => {
                buf[at..at + b.len()].copy_from_slice(b);
                at += b.len();
            }
            _ => ok = false,
        });
        ok
    }

    /// Unsigned `n`-byte value (1, 2, 4 or 8) at `addr` in the core's byte order (`value`).
    pub fn value(&self, addr: u64, n: u8) -> Option<u64> {
        let b = self.read(addr, n as u64)?;
        Some(read_uint(&b, self.little_endian))
    }

    /// Signed `n`-byte value at `addr`.
    pub fn signed(&self, addr: u64, n: u8) -> Option<i64> {
        self.value(addr, n).map(|v| sign_extend(v, n))
    }

    /// `lookup`: the file offset of `addr` and `n` bytes there when they are all mapped, or
    /// what the first segment holds when they are not.
    pub fn lookup(&self, addr: u64, n: u64) -> Option<(u64, Cow<'_, [u8]>)> {
        let (off, len) = self.locate(addr, n)?;
        let bytes = match self.read(addr, n) {
            Some(b) => b,
            None => Cow::Borrowed(self.raw(off, len)?),
        };
        Some((off, bytes))
    }
}

/// `readCore`: open a system core of the given detected kind as an address space. `phd` is the
/// heap dump it accompanies (z/OS needs its pointer width and name).
pub fn read_core(input: Input, phd: &Phd, kind: SigKind) -> Result<CoreFile> {
    match kind {
        SigKind::AixCore => return aix_core(input).map(|c| CoreFile::Supported(Box::new(c))),
        SigKind::Zos => return zos_core(input, phd),
        _ => {}
    }
    let size = input.len();
    if size < 16 || input.peek(0, 4) != [127, 69, 76, 70] {
        crate::bail!("Unrecognized core container. Expected ELF, an AIX process core, or z/OS DR1/DR2 records.");
    }
    let class = input.u8(4)?;
    let order = input.u8(5)?;
    if !matches!(class, 1 | 2) || !matches!(order, 1 | 2) {
        crate::bail!("Unsupported ELF class or byte order.");
    }
    let width: u8 = if class == 2 { 8 } else { 4 };
    let le = order == 1;
    let is64 = width == 8;
    let n = |at: u64, w: u8| input.uint(at, w, le);
    if n(16, 2)? != 4 {
        crate::bail!("Selected ELF file is not a system core (ET_CORE).");
    }
    let ph = n(if is64 { 32 } else { 28 }, width)?;
    let stride = n(if is64 { 54 } else { 42 }, 2)?;
    let mut count = n(if is64 { 56 } else { 44 }, 2)?;
    if count == 65535 {
        // PN_XNUM: the real count is sh_info of section header 0.
        let sh = n(if is64 { 40 } else { 32 }, width)?;
        let at = sh.checked_add(if is64 { 44 } else { 28 }).ok_or(CaptureError::Truncated { offset: sh })?;
        count = n(at, 4)?;
    }
    let table_end = count.checked_mul(stride).and_then(|t| t.checked_add(ph));
    if stride < if is64 { 56 } else { 32 } || table_end.is_none_or(|e| e > size) {
        crate::bail!("Truncated ELF program headers.");
    }
    let machine = n(18, 2)?;
    let mut loads = Vec::new();
    let (mut pid, mut truncated) = (0u64, 0u64);
    for i in 0..count {
        let p = ph + i * stride;
        let kind = n(p, 4)?;
        let off = n(p + if is64 { 8 } else { 4 }, width)?;
        let len = n(p + if is64 { 32 } else { 16 }, width)?;
        if kind == 1 && len > 0 {
            let addr = n(p + if is64 { 16 } else { 8 }, width)?;
            let available = len.min(size.saturating_sub(off));
            if available < len {
                truncated += 1;
            }
            if available > 0 {
                let Some(end) = addr.checked_add(available) else {
                    truncated += 1;
                    continue;
                };
                loads.push(Segment { addr, end, off });
            }
        } else if kind == 4 && is64 && matches!(machine, 62 | 183 | 21 | 22) {
            // NT_PRSTATUS notes name the process; the last one wins, as in the workbench.
            let end = off.saturating_add(len).min(size);
            let mut j = off;
            while j.saturating_add(12) <= end {
                let (namesz, descsz, nt) = (n(j, 4)?, n(j + 4, 4)?, n(j + 8, 4)?);
                let desc = j + 12 + namesz.div_ceil(4) * 4;
                let next = desc + descsz.div_ceil(4) * 4;
                if next > end {
                    break;
                }
                if nt == 3 && namesz == 5 && descsz >= 32 && input.at(j + 12, 4)? == b"CORE" {
                    pid = n(desc + 24, 4)?;
                }
                j = next;
            }
        }
    }
    let info = Info {
        format: "ELF",
        width,
        little_endian: le,
        machine: machine.to_string(),
        os_pid: pid,
        truncated,
        asid: None,
    };
    Ok(CoreFile::Supported(Box::new(Core::map(input, loads, info))))
}

/// `aixCore`: an AIX process core (`core_dumpxx`), big-endian, 32- or 64-bit.
fn aix_core(input: Input) -> Result<Core> {
    let size = input.len();
    let u = |p: u64, n: u8| input.uint(p, n, false);
    let version = u(4, 4)?;
    let width: u8 = if version == 0x0fee_ddb2 || (u(0x420, 4)? & 1) != 0 { 8 } else { 4 };
    let mut entries = Vec::new();
    let mut truncated: u64 = if u(1, 1)? & 128 != 0 { 1 } else { 0 };
    let region = |addr: u64, total: u64, off: u64, entries: &mut Vec<Segment>, truncated: &mut u64| {
        if off == 0 || total == 0 {
            return;
        }
        let n = total.min(size.saturating_sub(off));
        if n < total {
            *truncated += 1;
        }
        if n > 0 {
            if let Some(end) = addr.checked_add(n) {
                entries.push(Segment { addr, end, off });
            }
        }
    };
    let q = |p: u64| u(p, 8);
    let (loader, loader_size, fds) = (q(16)?, q(24)?, q(8)?);
    if fds == 0 || loader <= fds || loader >= size {
        crate::bail!("Invalid AIX core header offsets.");
    }
    region(u(72, 8)?, q(80)?, q(64)?, &mut entries, &mut truncated);
    region(u(96, 8)?, q(104)?, q(88)?, &mut entries, &mut truncated);
    for (count, off, stride) in [(q(48)?, q(56)?, 32u64), (q(128)?, q(136)?, 24u64)] {
        if off > size || count > (size - off) / stride {
            crate::bail!("Truncated AIX memory range table.");
        }
        for i in 0..count {
            let p = off + i * stride;
            region(u(p, 8)?, q(p + 8)?, q(p + 16)?, &mut entries, &mut truncated);
        }
    }
    let stop = size.min(loader.saturating_add(loader_size));
    let head: u64 = if width == 8 { 8 } else { 4 };
    let w = width as u64;
    let mut p = loader;
    while p < stop {
        if p + head + 5 * w > stop {
            truncated += 1;
            break;
        }
        region(u(p + head + 3 * w, width)?, u(p + head + 4 * w, width)?, u(p + head, width)?, &mut entries, &mut truncated);
        let next = u(p, 4)?;
        if next == 0 {
            break;
        }
        if next < head + 5 * w || p + next > stop {
            truncated += 1;
            break;
        }
        p += next;
    }
    let info = Info {
        format: "AIX core",
        width,
        little_endian: false,
        machine: "POWER".to_string(),
        os_pid: 0,
        truncated,
        asid: None,
    };
    Ok(Core::map(input, entries, info))
}

/// `zosCore`: z/OS DR1/DR2 page records, plain or with record descriptor words. Pages of one
/// private address space are merged with the common areas; the JVM's address space is the one
/// whose J9RAS names the PHD's PID.
fn zos_core(input: Input, phd: &Phd) -> Result<CoreFile> {
    const STEP: u64 = 4160;
    const SHARED: u32 = 0xc9c1_d9c8;
    const DR1: u32 = 0xc4d9_f140;
    const DR2: u32 = 0xc4d9_f240;
    let size = input.len();
    let first = input.u32(0, false)?;
    let headers: Vec<u64> = if first == DR1 || first == DR2 {
        if !size.is_multiple_of(STEP) {
            crate::bail!("Truncated z/OS dump. Expected 4160 bytes per DR1 or DR2 record.");
        }
        (0..size / STEP).map(|i| i * STEP).collect()
    } else {
        let Some(records) = variable_records(&input) else {
            crate::bail!("Invalid z/OS record descriptor. Preserve binary RDW or BDW records during transfer.");
        };
        let records = records.map_err(CaptureError::Format)?;
        let mut at = Vec::with_capacity(records.len());
        for (p, n) in records {
            if n != STEP {
                crate::bail!("Unexpected z/OS page record size {n}.");
            }
            at.push(p);
        }
        at
    };
    // Address spaces in first-seen order; each keeps the first copy of a page.
    let mut order: Vec<u32> = Vec::new();
    let mut spaces: HashMap<u32, HashMap<u64, u64>> = HashMap::new();
    for p in headers {
        let sig = input.u32(p, false)?;
        let asid = input.u32(p + 12, false)?;
        if sig != DR1 && sig != DR2 {
            crate::bail!("Invalid z/OS page header at {p}.");
        }
        if asid >= 0x8000_0000 && asid != SHARED {
            continue;
        }
        let addr = if sig == DR1 { input.u32(p + 20, false)? as u64 } else { input.u64(p + 20, false)? };
        let map = spaces.entry(asid).or_insert_with(|| {
            order.push(asid);
            HashMap::new()
        });
        map.entry(addr).or_insert(p + 64);
    }
    let private: Vec<u32> = order.iter().copied().filter(|&id| id != 1 && id != SHARED && id != 0).collect();
    let candidates = if private.is_empty() { order.iter().copied().filter(|&id| id != SHARED).collect() } else { private };
    let pid = tenure_core::Stamp::parse(phd.name()).map(|s| s.pid as u64).filter(|&p| p != 0);
    let mut matched: Vec<Core> = Vec::new();
    let mut only: Option<Core> = None;
    let single = candidates.len() == 1;
    for &asid in &candidates {
        let mut pages: HashMap<u64, u64> = spaces.get(&SHARED).cloned().unwrap_or_default();
        for id in [1, asid] {
            if let Some(space) = spaces.get(&id) {
                pages.extend(space.iter().map(|(&a, &o)| (a, o)));
            }
        }
        let segs: Vec<Segment> =
            pages.into_iter().filter_map(|(addr, off)| Some(Segment { addr, end: addr.checked_add(4096)?, off })).collect();
        let info = Info {
            format: "z/OS DR dump",
            width: phd.width,
            little_endian: false,
            machine: "s390".to_string(),
            os_pid: 0,
            truncated: 0,
            asid: Some(asid),
        };
        let core = Core::map(input.clone(), segs, info);
        let core_pid = core.pid();
        if core_pid != 0 && pid.is_none_or(|p| p == core_pid) {
            matched.push(core);
        } else if single {
            only = Some(core);
        }
    }
    if matched.len() == 1 {
        return Ok(CoreFile::Supported(Box::new(matched.pop().expect("one match"))));
    }
    if single {
        if let Some(core) = only.or_else(|| matched.pop()) {
            return Ok(CoreFile::Supported(Box::new(core)));
        }
    }
    Ok(CoreFile::Unsupported {
        name: input.name().to_string(),
        detail: format!(
            "Recognized z/OS dump with {} candidate address spaces. A unique JVM address space could not be associated with this PHD.",
            candidates.len()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core_with(spans: Vec<Segment>, bytes: Vec<u8>) -> Core {
        let info = Info {
            format: "ELF",
            width: 8,
            little_endian: true,
            machine: "62".into(),
            os_pid: 0,
            truncated: 0,
            asid: None,
        };
        Core::map(Input::from_vec("core", bytes, 0), spans, info)
    }

    #[test]
    fn address_map_reads_across_and_between_segments() {
        let bytes: Vec<u8> = (0..64u8).collect();
        let core = core_with(
            vec![
                Segment { addr: 0x1000, end: 0x1010, off: 0 },
                Segment { addr: 0x1010, end: 0x1020, off: 32 },
                Segment { addr: 0x2000, end: 0x2008, off: 56 },
                // Overlaps the first; starts later, so it wins for its range.
                Segment { addr: 0x1008, end: 0x100c, off: 16 },
            ],
            bytes,
        );
        assert_eq!(core.locate(0x1000, 100), Some((0, 16)));
        assert_eq!(core.locate(0x1009, 100), Some((17, 3)));
        assert_eq!(core.locate(0x100c, 100), Some((12, 4)));
        assert_eq!(core.locate(0x0fff, 1), None);
        assert_eq!(core.locate(0x1020, 1), None);
        assert_eq!(&*core.read(0x100e, 4).unwrap(), &[14, 15, 32, 33]);
        assert!(core.read(0x101e, 4).is_none());
        assert_eq!(core.value(0x2000, 4), Some(u32::from_le_bytes([56, 57, 58, 59]) as u64));
        assert!(core.contains(0x1000, 0x20));
        assert!(!core.contains(0x1000, 0x21));
        let (off, partial) = core.lookup(0x101e, 8).unwrap();
        assert_eq!((off, &*partial), (46, &[46u8, 47][..]));
        let mut buf = [0u8; 3];
        assert!(core.read_into(0x100f, &mut buf));
        assert_eq!(buf, [15, 32, 33]);
        assert!(core.value(u64::MAX - 2, 8).is_none());
    }

    #[test]
    fn segments_past_the_file_end_are_not_read() {
        let core = core_with(vec![Segment { addr: 0x1000, end: 0x2000, off: 8 }], vec![0; 16]);
        assert!(core.read(0x1000, 8).is_some());
        assert!(core.read(0x1000, 9).is_none());
    }
}
