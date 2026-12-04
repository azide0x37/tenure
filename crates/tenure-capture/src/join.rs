//! Joining companions to the heap: thread roots and stacks, class loader links. Port of
//! `joinThreads` and `joinLoaders` in `work/browser-src/companions.js`.
//!
//! A javacore address becomes a GC root only when the PHD has an instance there whose class
//! is, or extends, `java/lang/Thread`. A frame is kept only when exactly one PHD class has its
//! declaring class's name; the rest are counted as omitted. Frames keep the javacore reader's
//! parse exactly, including the workbench's handling of `(Compiled Code)` frames.

use crate::catalog::Catalog;
use crate::hprof::{JoinedThread, StackFrame};
use crate::javacore::Javacore;

/// Threads that became roots, and how many frames had no unique declaring class.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadJoin {
    pub joined: Vec<JoinedThread>,
    pub omitted_frames: u64,
}

impl ThreadJoin {
    pub fn frames(&self) -> u64 {
        self.joined.iter().map(|t| t.frames.len() as u64).sum()
    }
}

/// The class of the instance at `id` or its first superclass named `java/lang/Thread`.
pub fn thread_class(cat: &Catalog, id: u64) -> Option<u64> {
    let mut ty = cat.matches.get(&id).copied().flatten();
    let mut steps = 0usize;
    while let Some(t) = ty.filter(|&t| t != 0) {
        let class = cat.class(t).ok()?;
        if class.name == "java/lang/Thread" {
            return Some(t);
        }
        steps += 1;
        if steps > cat.types.len() {
            return None;
        }
        ty = Some(class.parent);
    }
    None
}

/// `joinThreads`: every javacore thread whose object is a PHD Thread instance, numbered from 1
/// in the javacore's `byObject` order.
pub fn join_threads(jc: &Javacore, cat: &Catalog) -> ThreadJoin {
    let mut out = ThreadJoin::default();
    for (&id, &index) in jc.by_object.iter() {
        if thread_class(cat, id).is_none() {
            continue;
        }
        let t = &jc.threads[index];
        let mut frames = Vec::with_capacity(t.frames.len());
        for f in &t.frames {
            let mut candidates = cat.by_name(&f.cls);
            match (candidates.next(), candidates.next()) {
                (Some(c), None) => frames.push(StackFrame {
                    method: f.method.clone(),
                    file: (!f.file.is_empty()).then(|| f.file.clone()),
                    class_serial: c.serial,
                    line: f.line as i32,
                }),
                _ => out.omitted_frames += 1,
            }
        }
        let serial = out.joined.len() as u32 + 1;
        out.joined.push(JoinedThread { id, serial, name: t.name.clone(), frames });
    }
    out
}

/// `joinLoaders`: give a class its loader object when exactly one of the loaders the javacore
/// lists for its name is a PHD instance of the loader class the javacore names, and the class
/// holds a reference to it. Returns the number of links made.
pub fn join_loaders(jc: &Javacore, cat: &mut Catalog) -> u64 {
    let mut count = 0;
    for (name, ids) in jc.class_loaders.iter() {
        let classes: Vec<u64> = cat.by_name(name).map(|c| c.id).collect();
        for class in classes {
            let Ok(c) = cat.class(class) else { continue };
            let matches: Vec<u64> = ids
                .iter()
                .copied()
                .filter(|id| {
                    let Some(object_type) = cat.matches.get(id).copied().flatten() else { return false };
                    let loader_name = jc.loaders.get(id);
                    cat.class(object_type).is_ok_and(|t| Some(&t.name) == loader_name) && c.refs.contains(id)
                })
                .collect();
            if let [loader] = matches[..] {
                if let Some(c) = cat.class_mut(class) {
                    c.loader = loader;
                    count += 1;
                }
            }
        }
    }
    count
}
