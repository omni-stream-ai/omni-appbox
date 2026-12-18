use crate::{
    local::{self, Result},
    runtime::validate_name,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex},
    thread,
    time::Duration,
};

const MAX_JOBS: usize = 64;
const RETRY_DELAY: Duration = Duration::from_millis(500);

static QUEUE: Queue = Queue::new();

struct Launch {
    target: String,
    profile: String,
}

enum Status {
    Queued(Launch),
    Starting,
    Started(String),
    Failed,
    Cancelled,
}

impl Status {
    fn pending(&self) -> bool {
        matches!(self, Self::Queued(_) | Self::Starting)
    }
}

struct Job {
    id: String,
    project: String,
    status: Status,
}

impl Job {
    fn snapshot(&self) -> Value {
        let status = match self.status {
            Status::Queued(_) => "queued",
            Status::Starting => "starting",
            Status::Started(_) => "started",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
        };
        let mut value = json!({"id": self.id, "project": self.project, "status": status});
        match &self.status {
            Status::Started(id) => value["session_id"] = json!(id),
            Status::Failed => value["error"] = json!("failed to start local session"),
            _ => {}
        }
        value
    }
}

struct State {
    jobs: VecDeque<Job>,
    worker_active: bool,
}

impl State {
    fn terminal_to_evict(&self) -> Result<Option<usize>> {
        if self.jobs.len() < MAX_JOBS {
            return Ok(None);
        }
        self.jobs
            .iter()
            .position(|job| !job.status.pending())
            .map(Some)
            .ok_or_else(|| "local job queue is full".into())
    }
}

struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

impl Queue {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                jobs: VecDeque::new(),
                worker_active: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn run(&self, start: impl Fn(&str, &str, &str, &str) -> Result<String>) {
        let mut state = self.state.lock().unwrap();
        loop {
            let Some(job) = state
                .jobs
                .iter_mut()
                .find(|job| matches!(job.status, Status::Queued(_)))
            else {
                state.worker_active = false;
                return;
            };
            // Claim the job under the same lock used by cancellation.
            let Status::Queued(launch) = std::mem::replace(&mut job.status, Status::Starting)
            else {
                unreachable!();
            };
            let (id, project) = (job.id.clone(), job.project.clone());
            drop(state);

            let result = start(&project, &launch.target, &launch.profile, "headless");

            state = self.state.lock().unwrap();
            // Starting jobs cannot be cancelled or evicted.
            let job = state.jobs.iter_mut().find(|job| job.id == id).unwrap();
            job.status = match result {
                Ok(session_id) => Status::Started(session_id),
                Err(error) if is_capacity_error(&error.to_string()) => Status::Queued(launch),
                Err(_) => Status::Failed,
            };
            if matches!(job.status, Status::Queued(_)) {
                (state, _) = self
                    .changed
                    .wait_timeout_while(state, RETRY_DELAY, |state| {
                        state
                            .jobs
                            .iter()
                            .any(|job| job.id == id && matches!(job.status, Status::Queued(_)))
                    })
                    .unwrap();
            }
        }
    }

    fn list(&self) -> Value {
        Value::Array(
            self.state
                .lock()
                .unwrap()
                .jobs
                .iter()
                .map(Job::snapshot)
                .collect(),
        )
    }

    fn cancel(&self, id: &str) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let job = state
            .jobs
            .iter_mut()
            .find(|job| job.id == id)
            .ok_or("unknown local job")?;
        match job.status {
            Status::Queued(_) => {
                job.status = Status::Cancelled;
                self.changed.notify_one();
            }
            Status::Cancelled => {}
            _ => return Err("local job is no longer queued".into()),
        }
        Ok(())
    }
}

fn is_capacity_error(error: &str) -> bool {
    let error = error
        .strip_prefix("failed to start browser: error: ")
        .unwrap_or(error);
    if error == "local session limit reached" {
        return true;
    }
    error
        .strip_prefix("local session limit reached (")
        .and_then(|detail| detail.strip_suffix(" concurrent sessions)"))
        .is_some_and(|count| !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit()))
}

pub fn submit(project: &str, target: &str, profile: &str) -> Result<Value> {
    validate_name("project", project)?;
    if !profile.is_empty() {
        validate_name("profile", profile)?;
    }
    let job = Job {
        id: format!("job-{}", local::unique()?),
        project: project.into(),
        status: Status::Queued(Launch {
            target: target.into(),
            profile: profile.into(),
        }),
    };
    let mut state = QUEUE.state.lock().unwrap();
    let evict = state.terminal_to_evict()?;
    if !state.worker_active {
        thread::Builder::new()
            .name("appbox-queue".into())
            .spawn(|| QUEUE.run(local::start_agent_session))?;
        state.worker_active = true;
    }
    let snapshot = job.snapshot();
    if let Some(index) = evict {
        state.jobs.remove(index);
    }
    state.jobs.push_back(job);
    Ok(snapshot)
}

pub fn list() -> Value {
    QUEUE.list()
}

pub fn cancel(id: &str) -> Result<()> {
    QUEUE.cancel(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, sync::mpsc};

    fn job(id: &str) -> Job {
        Job {
            id: id.into(),
            project: id.into(),
            status: Status::Queued(Launch {
                target: "https://user:password@example.test/private?token=secret".into(),
                profile: "private-profile".into(),
            }),
        }
    }

    #[test]
    fn retries_the_head_only_for_capacity_and_redacts_failure() {
        let queue = Queue::new();
        queue.state.lock().unwrap().jobs = VecDeque::from([job("a"), job("b"), job("c")]);
        let calls = RefCell::new(Vec::new());
        queue.run(|project, target, profile, mode| {
            assert_eq!(mode, "headless");
            let mut calls = calls.borrow_mut();
            calls.push(project.to_owned());
            match calls.len() {
                1 => Err("failed to start browser: error: local session limit reached (2 concurrent sessions)".into()),
                2 => Ok("local-a".into()),
                3 => Err(format!("could not open {target} with {profile}").into()),
                _ => Ok("local-c".into()),
            }
        });
        assert_eq!(calls.into_inner(), ["a", "a", "b", "c"]);
        assert_eq!(
            queue.list(),
            json!([
                {"id": "a", "project": "a", "status": "started", "session_id": "local-a"},
                {"id": "b", "project": "b", "status": "failed", "error": "failed to start local session"},
                {"id": "c", "project": "c", "status": "started", "session_id": "local-c"}
            ])
        );
    }

    #[test]
    fn cancels_only_unclaimed_jobs() {
        let queue = Queue::new();
        queue.state.lock().unwrap().jobs = VecDeque::from([job("a"), job("b")]);
        let (started, start_received) = mpsc::channel();
        let (resume, resumed) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                queue.run(move |project, _, _, _| {
                    assert_eq!(project, "a");
                    started.send(()).unwrap();
                    resumed.recv().unwrap();
                    Ok("local-a".into())
                });
            });
            start_received.recv().unwrap();
            let starting = queue.list()[0]["status"].clone();
            let cancel_starting = queue.cancel("a");
            let cancel_queued = queue.cancel("b");
            resume.send(()).unwrap();
            assert_eq!(starting, "starting");
            assert!(cancel_starting.is_err());
            assert!(cancel_queued.is_ok());
        });
        assert_eq!(queue.list()[1]["status"], "cancelled");
        assert!(queue.cancel("b").is_ok());
        assert!(queue.cancel("unknown").is_err());
    }

    #[test]
    fn full_queue_evicts_only_terminal_jobs() {
        let queue = Queue::new();
        let mut state = queue.state.lock().unwrap();
        state.jobs = (0..MAX_JOBS).map(|index| job(&index.to_string())).collect();
        state.jobs[0].status = Status::Starting;
        assert!(state.terminal_to_evict().is_err());
        state.jobs[2].status = Status::Cancelled;
        state.jobs[4].status = Status::Failed;
        assert_eq!(state.terminal_to_evict().unwrap(), Some(2));
    }

    #[test]
    fn does_not_retry_errors_that_merely_mention_capacity() {
        assert!(is_capacity_error("local session limit reached"));
        assert!(!is_capacity_error(
            "navigation failed: local session limit reached"
        ));
        assert!(!is_capacity_error(
            "failed to start browser: error: local session limit reached (https://example.test/)"
        ));
    }
}
