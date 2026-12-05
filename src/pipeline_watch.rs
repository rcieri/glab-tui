//! Pipelines watched with `w` on the Pipelines tab, polled until they stop
//! running so the outcome can be announced.
//!
//! A watch polls its own pipeline only, with at most one poll in flight:
//! `take_due_polls` starts a poll and `settle` ends it, so nothing runs
//! between two polls. Each watch keeps the client and project it was started
//! with and keeps polling after a repository or group switch, so its replies
//! travel on the raw event sender, never through a `ScopedSender`.

use crate::domain::client::GitlabClient;
use crate::domain::dashboard::PipelineOutcome;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::{Duration, Instant};

/// Polls in a row that may fail before a watch gives up.
const MAX_FAILED_POLLS: u8 = 3;

/// Whether a pipeline with `status` is still worth watching.
pub fn is_running(status: &str) -> bool {
    PipelineOutcome::of(status) == PipelineOutcome::InProgress
}

/// How every message about a watched pipeline names it: `Pipeline #12 on main`.
pub fn watch_label(pipeline_term: &str, pipeline_id: u64, ref_name: &str) -> String {
    if ref_name.is_empty() {
        format!("{pipeline_term} #{pipeline_id}")
    } else {
        format!("{pipeline_term} #{pipeline_id} on {ref_name}")
    }
}

/// What a new watch polls and how it is named.
pub struct WatchTarget {
    pub project: String,
    pub label: String,
    pub client: GitlabClient,
}

struct Watch {
    target: WatchTarget,
    last_poll: Option<Instant>,
    is_polling: bool,
    failed_polls: u8,
}

/// A poll `take_due_polls` started. Its reply goes to `settle`.
pub struct DuePoll {
    pub pipeline_id: u64,
    pub project: String,
    pub client: GitlabClient,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PollVerdict {
    /// The pipeline still runs, or a failed poll is retried at the next one.
    KeepWatching,
    /// The pipeline stopped running and is no longer watched.
    Finished(FinishedPipeline),
    /// Too many polls failed in a row: the pipeline is no longer watched.
    GaveUp { message: String },
    /// No watch waits for the reply: it was unwatched while the poll ran.
    NotWatched,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FinishedPipeline {
    pub project: String,
    pub status: String,
    pub message: String,
}

#[derive(Default)]
pub struct PipelineWatches(HashMap<u64, Watch>);

impl PipelineWatches {
    pub fn is_watched(&self, pipeline_id: u64) -> bool {
        self.0.contains_key(&pipeline_id)
    }

    /// Starts watching `pipeline_id`. Its first poll is due at once.
    pub fn watch(&mut self, pipeline_id: u64, target: WatchTarget) {
        self.0.insert(
            pipeline_id,
            Watch {
                target,
                last_poll: None,
                is_polling: false,
                failed_polls: 0,
            },
        );
    }

    /// Stops watching `pipeline_id`. Returns its label, when it was watched.
    pub fn unwatch(&mut self, pipeline_id: u64) -> Option<String> {
        self.0.remove(&pipeline_id).map(|watch| watch.target.label)
    }

    /// Starts the polls due at `now`: of each watch with no poll in flight
    /// that was never polled or last polled `interval` ago.
    pub fn take_due_polls(
        &mut self,
        now: Instant,
        interval: Duration,
    ) -> impl Iterator<Item = DuePoll> + '_ {
        self.0.iter_mut().filter_map(move |(&pipeline_id, watch)| {
            let is_due = !watch.is_polling
                && watch
                    .last_poll
                    .is_none_or(|last| now.duration_since(last) >= interval);
            if !is_due {
                return None;
            }
            watch.is_polling = true;
            watch.last_poll = Some(now);
            Some(DuePoll {
                pipeline_id,
                project: watch.target.project.clone(),
                client: watch.target.client.clone(),
            })
        })
    }

    /// Ends the poll of `pipeline_id` with its status, or why it failed.
    pub fn settle(&mut self, pipeline_id: u64, result: Result<String, String>) -> PollVerdict {
        let Entry::Occupied(mut entry) = self.0.entry(pipeline_id) else {
            return PollVerdict::NotWatched;
        };
        let watch = entry.get_mut();
        watch.is_polling = false;
        match result {
            Ok(status) if is_running(&status) => {
                watch.failed_polls = 0;
                PollVerdict::KeepWatching
            }
            Err(_) if watch.failed_polls + 1 < MAX_FAILED_POLLS => {
                watch.failed_polls += 1;
                PollVerdict::KeepWatching
            }
            Ok(status) => {
                let target = entry.remove().target;
                PollVerdict::Finished(FinishedPipeline {
                    message: format!("{} {}", target.label, outcome_phrase(&status)),
                    project: target.project,
                    status,
                })
            }
            Err(reason) => PollVerdict::GaveUp {
                message: format!("Stopped watching {}: {reason}", entry.remove().target.label),
            },
        }
    }
}

/// How a message ends for a pipeline that stopped with `status`.
fn outcome_phrase(status: &str) -> String {
    match status {
        "success" => "succeeded".to_string(),
        "failed" => "failed".to_string(),
        "canceled" | "cancelled" => "was canceled".to_string(),
        "skipped" => "was skipped".to_string(),
        "manual" => "is waiting for a manual action".to_string(),
        other => format!("stopped with status {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_secs(15);

    fn client() -> GitlabClient {
        GitlabClient {
            is_github: false,
            backend: crate::backend::create_backend(false),
            tx: None,
            page_size: 30,
            api_per_page: 30,
            show_read_notifications: false,
            opened_pipeline: None,
        }
    }

    fn watching(pipeline_id: u64) -> PipelineWatches {
        let mut watches = PipelineWatches::default();
        watches.watch(
            pipeline_id,
            WatchTarget {
                project: "group/project".to_string(),
                label: watch_label("Pipeline", pipeline_id, "main"),
                client: client(),
            },
        );
        watches
    }

    fn due_ids(watches: &mut PipelineWatches, now: Instant) -> Vec<u64> {
        watches
            .take_due_polls(now, INTERVAL)
            .map(|poll| poll.pipeline_id)
            .collect()
    }

    #[test]
    fn a_new_watch_polls_at_once_then_waits_the_interval_after_each_reply() {
        let start = Instant::now();
        let mut watches = watching(7);

        assert_eq!(due_ids(&mut watches, start), vec![7]);
        assert_eq!(
            watches.settle(7, Ok("running".to_string())),
            PollVerdict::KeepWatching
        );
        assert_eq!(
            due_ids(&mut watches, start + INTERVAL - Duration::from_secs(1)),
            Vec::<u64>::new()
        );
        assert_eq!(due_ids(&mut watches, start + INTERVAL), vec![7]);
    }

    #[test]
    fn a_poll_in_flight_starts_no_second_one_however_long_it_takes() {
        let start = Instant::now();
        let mut watches = watching(7);

        assert_eq!(due_ids(&mut watches, start), vec![7]);
        assert_eq!(
            due_ids(&mut watches, start + INTERVAL * 10),
            Vec::<u64>::new()
        );
    }

    #[test]
    fn a_pipeline_that_stopped_running_is_announced_and_unwatched() {
        let cases = [
            ("success", "Pipeline #7 on main succeeded"),
            ("failed", "Pipeline #7 on main failed"),
            ("canceled", "Pipeline #7 on main was canceled"),
            ("skipped", "Pipeline #7 on main was skipped"),
            (
                "manual",
                "Pipeline #7 on main is waiting for a manual action",
            ),
        ];
        for (status, message) in cases {
            let mut watches = watching(7);
            let _ = due_ids(&mut watches, Instant::now());

            assert_eq!(
                watches.settle(7, Ok(status.to_string())),
                PollVerdict::Finished(FinishedPipeline {
                    project: "group/project".to_string(),
                    status: status.to_string(),
                    message: message.to_string(),
                }),
                "{status}"
            );
            assert!(!watches.is_watched(7), "{status}");
        }
    }

    #[test]
    fn pending_and_created_pipelines_keep_their_watch() {
        for status in [
            "pending",
            "created",
            "preparing",
            "waiting_for_resource",
            "scheduled",
        ] {
            let mut watches = watching(7);
            let _ = due_ids(&mut watches, Instant::now());

            assert_eq!(
                watches.settle(7, Ok(status.to_string())),
                PollVerdict::KeepWatching,
                "{status}"
            );
        }
    }

    #[test]
    fn the_watch_gives_up_after_three_failed_polls_in_a_row() {
        let start = Instant::now();
        let mut watches = watching(7);
        for poll in 0..2 {
            let _ = due_ids(&mut watches, start + INTERVAL * poll);
            assert_eq!(
                watches.settle(7, Err("HTTP 502".to_string())),
                PollVerdict::KeepWatching
            );
        }
        let _ = due_ids(&mut watches, start + INTERVAL * 2);

        assert_eq!(
            watches.settle(7, Err("404 Not Found".to_string())),
            PollVerdict::GaveUp {
                message: "Stopped watching Pipeline #7 on main: 404 Not Found".to_string()
            }
        );
        assert!(!watches.is_watched(7));
    }

    #[test]
    fn a_successful_poll_restarts_the_failure_count() {
        let start = Instant::now();
        let mut watches = watching(7);
        let replies = [
            Err("HTTP 502".to_string()),
            Err("HTTP 502".to_string()),
            Ok("running".to_string()),
            Err("HTTP 502".to_string()),
            Err("HTTP 502".to_string()),
        ];
        for (poll, reply) in (0..).zip(replies) {
            let _ = due_ids(&mut watches, start + INTERVAL * poll);
            assert_eq!(watches.settle(7, reply), PollVerdict::KeepWatching);
        }
    }

    #[test]
    fn a_reply_after_unwatching_is_dropped() {
        let mut watches = watching(7);
        let _ = due_ids(&mut watches, Instant::now());
        assert_eq!(watches.unwatch(7).as_deref(), Some("Pipeline #7 on main"));

        assert_eq!(
            watches.settle(7, Ok("success".to_string())),
            PollVerdict::NotWatched
        );
    }

    #[test]
    fn a_label_without_a_ref_names_only_the_pipeline() {
        assert_eq!(watch_label("Action", 42, ""), "Action #42");
    }
}
