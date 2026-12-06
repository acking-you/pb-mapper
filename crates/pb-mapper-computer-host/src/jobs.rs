//! Background jobs: a program the agent starts and comes back to, such as
//! the app under test or a dev server. Output is kept in a bounded ring
//! addressed by absolute offsets, so a reader that falls behind learns what
//! it missed instead of reading it twice.

use crate::shell::{DRAIN_AFTER_EXIT, Tree, command, lock, pump, spawn_failure};
use pb_mapper_computer_proto::{
    Failure, FailureKind, JobInfo, JobOutputReply, JobOutputRequest, SpawnReply, SpawnRequest,
};
use std::collections::{BTreeMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

/// Jobs kept, running or finished.
const MAX_JOBS: usize = 32;
/// Output kept of each job.
const RING: usize = 1024 * 1024;
const DEFAULT_READ: u32 = 64 * 1024;
const MAX_READ: u32 = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Jobs {
    table: Mutex<Table>,
}

#[derive(Default)]
struct Table {
    next: u32,
    jobs: BTreeMap<u32, Job>,
}

struct Job {
    pid: Option<u32>,
    command: String,
    shared: Arc<Mutex<Shared>>,
    tree: Arc<Tree>,
}

struct Shared {
    ring: Ring,
    running: bool,
    exit_code: Option<i32>,
}

pub(crate) struct Ring {
    data: VecDeque<u8>,
    /// The absolute offset of `data[0]`.
    start: u64,
    capacity: usize,
}

impl Ring {
    pub fn new(capacity: usize) -> Self {
        Self {
            data: VecDeque::new(),
            start: 0,
            capacity,
        }
    }
    pub fn end(&self) -> u64 {
        self.start + self.data.len() as u64
    }
    pub fn push(&mut self, bytes: &[u8]) {
        self.data.extend(bytes);
        let excess = self.data.len().saturating_sub(self.capacity);
        if excess > 0 {
            self.data.drain(..excess);
            self.start += excess as u64;
        }
    }
    /// Up to `max` bytes from `offset`, or from the oldest kept, cut at a
    /// character boundary: where they start, and them.
    /// `open`: more output may come, so a character not yet whole is left
    /// for a later read too, not only one `max` cut.
    pub fn read(&self, offset: u64, max: usize, open: bool) -> (u64, Vec<u8>) {
        let mut from = offset.clamp(self.start, self.end());
        let mut skip = (from - self.start) as usize;
        // Older output was dropped: skip what is left of a character the
        // drop cut.
        if from > offset {
            let cut = self
                .data
                .range(skip..)
                .take(3)
                .take_while(|&&b| b & 0xc0 == 0x80)
                .count();
            skip += cut;
            from += cut as u64;
        }
        let mut bytes: Vec<u8> = self.data.range(skip..).take(max).copied().collect();
        if let Err(error) = std::str::from_utf8(&bytes)
            && error.error_len().is_none()
            && (bytes.len() == max || open)
        {
            bytes.truncate(error.valid_up_to());
        }
        (from, bytes)
    }
}

/// The host stopping ends its jobs: each waiter holds its tree too, so the
/// table kills them itself.
impl Drop for Jobs {
    fn drop(&mut self) {
        for job in lock(&self.table).jobs.values() {
            job.tree.kill();
        }
    }
}

impl Jobs {
    pub fn spawn(&self, request: SpawnRequest) -> Result<SpawnReply, Failure> {
        let mut table = lock(&self.table);
        if table.jobs.len() >= MAX_JOBS {
            // Forget the oldest finished job to make room.
            let finished = table
                .jobs
                .iter()
                .find(|(_, job)| !lock(&job.shared).running)
                .map(|(id, _)| *id);
            match finished {
                Some(id) => {
                    table.jobs.remove(&id);
                }
                None => {
                    return Err(Failure::new(
                        FailureKind::Busy,
                        "32 jobs are running; kill one first",
                    ));
                }
            }
        }
        let mut command = command(
            &request.command,
            request.args.as_deref(),
            request.shell,
            request.cwd.as_deref(),
            &request.env,
        )?;
        command.stdin(Stdio::null());
        let mut child = command.spawn().map_err(spawn_failure)?;
        let pid = child.id();
        let tree = match Tree::adopt(&child) {
            Ok(tree) => Arc::new(tree),
            Err(failure) => {
                let _ = child.start_kill();
                return Err(failure);
            }
        };
        let shared = Arc::new(Mutex::new(Shared {
            ring: Ring::new(RING),
            running: true,
            exit_code: None,
        }));
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let pumps = {
            let shared = Arc::clone(&shared);
            async move {
                let into =
                    |shared: Arc<Mutex<Shared>>| move |bytes: &[u8]| lock(&shared).ring.push(bytes);
                let out = async {
                    if let Some(out) = out {
                        pump(out, into(Arc::clone(&shared))).await;
                    }
                };
                let err = async {
                    if let Some(err) = err {
                        pump(err, into(Arc::clone(&shared))).await;
                    }
                };
                tokio::join!(out, err);
            }
        };
        let mut pumping = tokio::spawn(pumps);
        {
            let shared = Arc::clone(&shared);
            let tree = Arc::clone(&tree);
            tokio::spawn(async move {
                let status = child.wait().await;
                // What is still in the pipes is read before the job says it
                // ended; a straggler holding them dies with the tree.
                if tokio::time::timeout(DRAIN_AFTER_EXIT, &mut pumping)
                    .await
                    .is_err()
                {
                    tree.kill();
                    if tokio::time::timeout(DRAIN_AFTER_EXIT, &mut pumping)
                        .await
                        .is_err()
                    {
                        pumping.abort();
                    }
                }
                // A job ends with its first process: what it left running
                // goes with it, and its group is never signalled again.
                tree.finish();
                let mut shared = lock(&shared);
                shared.running = false;
                shared.exit_code = status.ok().and_then(|status| status.code());
            });
        }
        table.next += 1;
        let id = table.next;
        let mut shown = request.command.clone();
        if let Some(args) = &request.args {
            shown.push(' ');
            shown.push_str(&args.join(" "));
        }
        shown.truncate(
            shown
                .char_indices()
                .nth(200)
                .map_or(shown.len(), |(at, _)| at),
        );
        table.jobs.insert(
            id,
            Job {
                pid,
                command: shown,
                shared,
                tree,
            },
        );
        Ok(SpawnReply { job: id, pid })
    }

    pub fn list(&self) -> Vec<JobInfo> {
        lock(&self.table)
            .jobs
            .iter()
            .map(|(id, job)| {
                let shared = lock(&job.shared);
                JobInfo {
                    job: *id,
                    pid: job.pid,
                    command: job.command.clone(),
                    running: shared.running,
                    exit_code: shared.exit_code,
                    output: shared.ring.end(),
                }
            })
            .collect()
    }

    pub fn output(&self, request: &JobOutputRequest) -> Result<JobOutputReply, Failure> {
        let table = lock(&self.table);
        let job = table
            .jobs
            .get(&request.job)
            .ok_or_else(|| Failure::not_found(format!("no job {}", request.job)))?;
        let shared = lock(&job.shared);
        let max = request.max_bytes.unwrap_or(DEFAULT_READ).clamp(1, MAX_READ) as usize;
        let (offset, bytes) = shared.ring.read(request.offset, max, shared.running);
        Ok(JobOutputReply {
            job: request.job,
            offset,
            next: offset + bytes.len() as u64,
            data: String::from_utf8_lossy(&bytes).into_owned(),
            running: shared.running,
            exit_code: shared.exit_code,
        })
    }

    pub fn kill(&self, id: u32) -> Result<(), Failure> {
        let table = lock(&self.table);
        let job = table
            .jobs
            .get(&id)
            .ok_or_else(|| Failure::not_found(format!("no job {id}")))?;
        job.tree.kill();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_reports_what_it_dropped() {
        let mut ring = Ring::new(8);
        ring.push(b"0123456789");
        assert_eq!((ring.start, ring.end()), (2, 10));
        assert_eq!(ring.read(0, 100, false), (2, b"23456789".to_vec()));
        assert_eq!(ring.read(8, 100, false), (8, b"89".to_vec()));
        assert_eq!(ring.read(50, 100, false), (10, Vec::new()));
        // A character cut by the limit waits for the next read.
        let mut text = Ring::new(64);
        text.push("a中".as_bytes());
        assert_eq!(text.read(0, 2, false), (0, b"a".to_vec()));
        assert_eq!(text.read(1, 3, false), (1, "中".as_bytes().to_vec()));
        // A character arriving in two reads of a running job is read whole.
        let mut split = Ring::new(64);
        split.push(&"中".as_bytes()[..2]);
        assert_eq!(split.read(0, 100, true), (0, Vec::new()));
        split.push(&"中".as_bytes()[2..]);
        assert_eq!(split.read(0, 100, true), (0, "中".as_bytes().to_vec()));
        // A drop that cut a character leaves no stray bytes in front.
        let mut dropped = Ring::new(3);
        dropped.push("a中b".as_bytes());
        assert_eq!(dropped.read(0, 100, false), (4, b"b".to_vec()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_finished_job_has_all_its_output() {
        let jobs = Jobs::default();
        let started = jobs
            .spawn(SpawnRequest {
                command: "yes 0123456789 | head -c 200000".into(),
                shell: pb_mapper_computer_proto::Shell::Sh,
                ..Default::default()
            })
            .unwrap();
        let mut finished = None;
        for _ in 0..500 {
            let listed = jobs.list();
            if let Some(job) = listed
                .iter()
                .find(|job| job.job == started.job && !job.running)
            {
                finished = Some(job.clone());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let finished = finished.expect("the job ends");
        assert_eq!(finished.exit_code, Some(0));
        assert_eq!(finished.output, 200_000);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_host_stopping_ends_its_jobs() {
        let jobs = Jobs::default();
        let started = jobs
            .spawn(SpawnRequest {
                command: "sleep".into(),
                args: Some(vec!["30".into()]),
                ..Default::default()
            })
            .unwrap();
        let pid = started.pid.unwrap() as i32;
        drop(jobs);
        let mut gone = false;
        for _ in 0..200 {
            // SAFETY: signal 0 only asks whether the process exists; once
            // it is a zombie the waiter reaps it.
            gone = unsafe { libc::kill(pid, 0) } != 0;
            if gone {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(gone, "job {pid} outlived the table");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_job_runs_in_the_background_and_can_be_killed() {
        let jobs = Jobs::default();
        let started = jobs
            .spawn(SpawnRequest {
                command: "echo ready; sleep 30".into(),
                shell: pb_mapper_computer_proto::Shell::Sh,
                ..Default::default()
            })
            .unwrap();
        let read = || {
            jobs.output(&JobOutputRequest {
                job: started.job,
                ..Default::default()
            })
            .unwrap()
        };
        for _ in 0..200 {
            if !read().data.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let output = read();
        assert_eq!(output.data, "ready\n");
        assert!(output.running);
        jobs.kill(started.job).unwrap();
        for _ in 0..200 {
            if !read().running {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(!read().running);
        assert_eq!(jobs.list().len(), 1);
        assert!(
            jobs.output(&JobOutputRequest {
                job: 99,
                ..Default::default()
            })
            .is_err()
        );
    }
}
