//! One run, start to finish.

use std::sync::atomic::{AtomicBool, Ordering};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use tenure_capture::{convert, CaptureError, ConvertRequest, Observer};
use tenure_core::report::RunReport;
use tenure_core::{DumpKind, JobId, Progress, RunRequest, Stage};

use crate::analysis::{self, Observed};
use crate::model::HeapModel;
use crate::{cache, demo, disk, memory, EngineConfig};

pub enum Emit {
    Progress(Progress),
    Partial(RunReport),
}

struct Relay<'a> {
    emit: &'a dyn Fn(Emit),
    cancel: &'a AtomicBool,
}

impl Observer for Relay<'_> {
    fn progress(&mut self, progress: Progress) {
        (self.emit)(Emit::Progress(progress));
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// `release` unloads the least recently used finished model when the analysis needs room.
pub fn run(
    request: &RunRequest,
    config: &EngineConfig,
    job: JobId,
    cancel: &AtomicBool,
    emit: &dyn Fn(Emit),
    release: &mut dyn FnMut() -> bool,
) -> Result<(RunReport, Arc<dyn HeapModel>), String> {
    let started = Instant::now();
    if config.demo {
        return demo::run(request, cancel, emit);
    }
    let mut report = RunReport::default();
    let run_dir = run_dir(config, request, job);

    let hprof = match request.inputs.heap_kind {
        DumpKind::Hprof => request.inputs.heap.clone(),
        _ => {
            // The HPROF written from a dump is at least as large as the dump itself, so less
            // free space than that cannot work; say so now rather than partway through.
            let need = std::fs::metadata(&request.inputs.heap).map(|m| m.len()).unwrap_or(0);
            let folder = config.cache_dir.display();
            if let Some(free) = disk::free_bytes(&run_dir).filter(|free| need > *free) {
                return Err(format!(
                    "There is not enough free disk space to read this dump: the working copy needs at least {} in {folder}, and {} is free there. Free some space on that disk and analyze it again.",
                    disk::size(need),
                    disk::size(free)
                ));
            }
            let conversion = convert(
                &ConvertRequest { inputs: &request.inputs, roots: request.options.roots, out_dir: &run_dir, timestamp_ms: None },
                &mut Relay { emit, cancel },
            )
            .map_err(|e| match &e {
                CaptureError::Io(io) if disk::is_full(io) => {
                    format!("The disk that holds Tenure's working files ({folder}) filled up while this dump was being read. Free some space on it and analyze the dump again.")
                }
                _ => e.to_string(),
            })?;
            report.source = Some(conversion.source);
            report.evidence = conversion.evidence;
            report.coverage = conversion.coverage;
            report.roots = Some(conversion.roots);
            report.validation = Some(conversion.validation);
            report.javacore = conversion.javacore;
            report.snap = conversion.snap;
            conversion.hprof
        }
    };
    report.hprof = Some(hprof.clone());
    emit(Emit::Partial(report.clone()));

    emit(Emit::Progress(Progress::new(Stage::Index, Some(0.0), "Indexing objects")));
    let resources = analysis::Resources {
        physical_memory_bytes: config.physical_memory_bytes.unwrap_or_else(memory::physical_memory_bytes),
        index_dir: run_dir.join("index"),
    };
    let model = analysis::analyze_with(
        &hprof,
        &report,
        &resources,
        cancel,
        &mut |observed| match observed {
            Observed::Progress(p) => emit(Emit::Progress(p)),
            Observed::Shallow(partial) => emit(Emit::Partial(partial)),
        },
        release,
    )?;
    model.fill(&mut report);
    report.retained_ready = true;
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok((report, model))
}

/// The directory a run writes into: the generated HPROF, and a disk-backed index if one is
/// needed. The cache pruner treats it as one unit.
pub fn run_dir(config: &EngineConfig, request: &RunRequest, job: JobId) -> PathBuf {
    config.cache_dir.join(cache::run_dir_name(request.instance.0, request.revision, job.0))
}
