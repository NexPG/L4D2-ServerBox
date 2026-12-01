// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Running,
    Done,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: usize,
    pub label: String,
    pub state: JobState,
    pub detail: String,
}

#[derive(Clone, Default)]
pub struct JobManager {
    jobs: Arc<Mutex<Vec<Job>>>,
    next_id: Arc<AtomicUsize>,
}

impl JobManager {
    pub fn spawn<F>(&self, label: impl Into<String>, task: F)
    where
        F: Future<Output = Result<String>> + Send + 'static,
    {
        let label = label.into();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut jobs = self.lock();
            jobs.push(Job {
                id,
                label: label.clone(),
                state: JobState::Running,
                detail: String::new(),
            });
        }

        let jobs = Arc::clone(&self.jobs);
        tokio::spawn(async move {
            let result = task.await;
            let mut jobs = jobs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.iter_mut().find(|job| job.id == id) {
                match result {
                    Ok(detail) => {
                        job.state = JobState::Done;
                        job.detail = detail;
                    }
                    Err(error) => {
                        job.state = JobState::Failed(error.to_string());
                    }
                }
            }
            if jobs.len() > 50 {
                jobs.remove(0);
            }
        });
    }

    pub fn snapshot(&self) -> Vec<Job> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Job>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::{JobManager, JobState};
    use std::time::Duration;

    #[tokio::test]
    async fn records_successful_job() {
        let jobs = JobManager::default();
        jobs.spawn("test", async { Ok("done".to_string()) });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let snapshot = jobs.snapshot();
            if let Some(job) = snapshot.iter().find(|j| j.label == "test")
                && job.state == JobState::Done
            {
                assert_eq!(job.detail, "done");
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "job did not finish");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn records_failed_job() {
        let jobs = JobManager::default();
        jobs.spawn("fail", async {
            Err(crate::error::Error::Other("boom".into()))
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let snapshot = jobs.snapshot();
            if let Some(job) = snapshot.iter().find(|j| j.label == "fail")
                && let JobState::Failed(msg) = &job.state
            {
                assert_eq!(msg, "boom");
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "job did not finish");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
