use crate::edl::TimelineProject;
use crate::error::CoreError;
use crate::ffmpeg::{build_export_command, run_ffmpeg_with_progress, FfmpegProgress};
use crate::model::ExportConfig;
use parking_lot::{Condvar, Mutex};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub enum JobStatus {
    Pending,
    Running(FfmpegProgress),
    Completed,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct ExportJob {
    pub id: u64,
    pub name: String,
    pub output_path: PathBuf,
    pub project: TimelineProject,
    pub config: ExportConfig,
    pub status: JobStatus,
    pub logs: Vec<String>,
}

/// Sequential background export queue runner inspired by Avidemux Joblist.
pub struct JobQueueManager {
    jobs: Arc<Mutex<Vec<ExportJob>>>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    next_id: Arc<Mutex<u64>>,
    active_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    shutdown: Arc<AtomicBool>,
    _worker: Option<std::thread::JoinHandle<()>>,
}

impl JobQueueManager {
    pub fn new(on_update: Arc<dyn Fn() + Send + Sync>) -> Self {
        let jobs: Arc<Mutex<Vec<ExportJob>>> = Arc::new(Mutex::new(Vec::new()));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let active_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));

        let jobs_w = Arc::clone(&jobs);
        let wake_w = Arc::clone(&wake);
        let cancel_w = Arc::clone(&active_cancel);
        let shutdown_w = Arc::clone(&shutdown);

        let worker = std::thread::spawn(move || loop {
            {
                let (lock, cvar) = &*wake_w;
                let mut run_enabled = lock.lock();
                while !*run_enabled && !shutdown_w.load(Ordering::Relaxed) {
                    cvar.wait(&mut run_enabled);
                }
                if shutdown_w.load(Ordering::Relaxed) {
                    return;
                }
            }

            let next_job = {
                let mut list = jobs_w.lock();
                if let Some(job) = list.iter_mut().find(|j| matches!(j.status, JobStatus::Pending)) {
                    job.status = JobStatus::Running(FfmpegProgress::default());
                    Some((job.id, job.project.clone(), job.config.clone(), job.output_path.clone()))
                } else {
                    None
                }
            };

            let Some((job_id, project, config, output_path)) = next_job else {
                // Queue drained -> pause runner until next start/enqueue
                *wake_w.0.lock() = false;
                on_update();
                continue;
            };

            on_update();

            let cancel_flag = Arc::new(AtomicBool::new(false));
            *cancel_w.lock() = Some(Arc::clone(&cancel_flag));

            let result = match build_export_command(&project, &config, &output_path) {
                Ok(prepared) => {
                    let jobs_p = Arc::clone(&jobs_w);
                    let notify_p = Arc::clone(&on_update);
                    let jobs_l = Arc::clone(&jobs_w);
                    run_ffmpeg_with_progress(
                        prepared,
                        &cancel_flag,
                        move |progress| {
                            if let Some(j) = jobs_p.lock().iter_mut().find(|j| j.id == job_id) {
                                j.status = JobStatus::Running(progress);
                            }
                            notify_p();
                        },
                        move |log_line| {
                            if let Some(j) = jobs_l.lock().iter_mut().find(|j| j.id == job_id) {
                                if j.logs.len() >= 200 {
                                    j.logs.remove(0);
                                }
                                j.logs.push(log_line);
                            }
                        },
                    )
                }
                Err(e) => Err(e),
            };

            *cancel_w.lock() = None;

            {
                let mut list = jobs_w.lock();
                if let Some(j) = list.iter_mut().find(|j| j.id == job_id) {
                    j.status = match result {
                        Ok(()) => JobStatus::Completed,
                        Err(CoreError::Cancelled) => JobStatus::Cancelled,
                        Err(e) => JobStatus::Failed(e.to_string()),
                    };
                }
            }
            on_update();
        });

        Self {
            jobs,
            wake,
            next_id: Arc::new(Mutex::new(1)),
            active_cancel,
            shutdown,
            _worker: Some(worker),
        }
    }

    pub fn enqueue(
        &self,
        name: String,
        output_path: PathBuf,
        project: TimelineProject,
        config: ExportConfig,
        auto_start: bool,
    ) -> u64 {
        let id = {
            let mut next = self.next_id.lock();
            let id = *next;
            *next += 1;
            id
        };
        self.jobs.lock().push(ExportJob {
            id,
            name,
            output_path,
            project,
            config,
            status: JobStatus::Pending,
            logs: Vec::new(),
        });
        if auto_start {
            self.start_all();
        }
        id
    }

    pub fn start_all(&self) {
        let (lock, cvar) = &*self.wake;
        *lock.lock() = true;
        cvar.notify_one();
    }

    pub fn cancel_active(&self) {
        if let Some(flag) = self.active_cancel.lock().as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn remove_job(&self, id: u64) {
        self.jobs
            .lock()
            .retain(|j| j.id != id || matches!(j.status, JobStatus::Running(_)));
    }

    pub fn clear_finished(&self) {
        self.jobs.lock().retain(|j| {
            matches!(j.status, JobStatus::Pending | JobStatus::Running(_))
        });
    }

    pub fn snapshot(&self) -> Vec<ExportJob> {
        self.jobs.lock().clone()
    }

    pub fn has_active_or_pending(&self) -> bool {
        self.jobs
            .lock()
            .iter()
            .any(|j| matches!(j.status, JobStatus::Pending | JobStatus::Running(_)))
    }
}

impl Drop for JobQueueManager {
    fn drop(&mut self) {
        self.cancel_active();
        self.shutdown.store(true, Ordering::Relaxed);
        self.wake.1.notify_all();
        if let Some(w) = self._worker.take() {
            let _ = w.join();
        }
    }
}
