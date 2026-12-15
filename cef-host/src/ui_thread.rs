//! Tasks posted to CEF's browser UI thread.

use cef::*;
use std::sync::{Arc, Mutex};

type Job = Box<dyn FnOnce() + Send>;

wrap_task! {
    struct UiJob {
        job: Arc<Mutex<Option<Job>>>,
    }

    impl Task {
        fn execute(&self) {
            let job = self.job.lock().unwrap_or_else(|error| error.into_inner()).take();
            if let Some(job) = job {
                job();
            }
        }
    }
}

fn ui_task(job: impl FnOnce() + Send + 'static) -> Task {
    UiJob::new(Arc::new(Mutex::new(Some(Box::new(job)))))
}

/// Returns false when CEF cannot accept tasks, including during shutdown.
pub(crate) fn post(job: impl FnOnce() + Send + 'static) -> bool {
    post_task(ThreadId::UI, Some(&mut ui_task(job))) == 1
}

pub(crate) fn post_delayed(delay_ms: i64, job: impl FnOnce() + Send + 'static) {
    post_delayed_task(ThreadId::UI, Some(&mut ui_task(job)), delay_ms);
}
