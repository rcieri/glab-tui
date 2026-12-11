//! Pipelines watched with `w` on the Pipelines tab, polled until they stop
//! running so the outcome can be announced.
//!
//! A watch polls its own pipeline only, with at most one poll in flight:
//! `take_due_polls` starts a poll and `settle` ends it, so nothing runs
//! between two polls. Every poll carries its own `PollNumber`, and `settle`
//! drops a reply whose number its watch no longer waits for, so a poll of a
//! watch that was stopped and started again cannot end the new watch's poll.
//! Each watch keeps the client and project it was started with and keeps
//! polling after a group switch, and after a repository switch that stays
//! on the same host, so its replies travel on the raw event sender, never
//! through a `ScopedSender`. `glab api` takes its host from the working
//! directory's remote, so a repository switch to another host stops every
//! GitLab watch (`stop_gitlab_watches`) instead of letting its polls reach
//! that host. `gh api` does not read the working directory's host, so
//! GitHub watches carry on.
//!
//! The `w` key and the polls live in `handlers::pipeline_watch`, the
//! outcome's desktop notification in `desktop_notification`.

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
    poll_in_flight: Option<PollNumber>,
    failed_polls: u8,
}

/// Which poll a reply answers. Unique for the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollNumber(u64);

/// A poll `take_due_polls` started. Its reply goes to `settle`.
pub struct DuePoll {
    pub pipeline_id: u64,
    pub number: PollNumber,
    pub project: String,
    pub client: GitlabClient,
}

/// What a poll found: the pipeline's status, or why the poll failed.
#[derive(Debug, Clone)]
pub struct PollReply {
    pub pipeline_id: u64,
    pub poll: PollNumber,
    pub result: Result<String, String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PollVerdict {
    /// The pipeline still runs, or a failed poll is retried at the next one.
    KeepWatching,
    /// The pipeline stopped running and is no longer watched.
    Finished(FinishedPipeline),
    /// Too many polls failed in a row: the pipeline is no longer watched.
    GaveUp { message: String },
    /// No watch waits for the reply: its watch was stopped, or stopped and
    /// started again, while the poll ran.
    NotWatched,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FinishedPipeline {
    pub project: String,
    pub status: String,
    pub message: String,
}

#[derive(Default)]
pub struct PipelineWatches {
    watches: HashMap<u64, Watch>,
    polls_started: u64,
}

impl PipelineWatches {
    pub fn is_watched(&self, pipeline_id: u64) -> bool {
        self.watches.contains_key(&pipeline_id)
    }

    /// Starts watching `pipeline_id`. Its first poll is due at once.
    pub fn watch(&mut self, pipeline_id: u64, target: WatchTarget) {
        self.watches.insert(
            pipeline_id,
            Watch {
                target,
                last_poll: None,
                poll_in_flight: None,
                failed_polls: 0,
            },
        );
    }

    /// Stops watching `pipeline_id`. Returns its label, when it was watched.
    pub fn unwatch(&mut self, pipeline_id: u64) -> Option<String> {
        self.watches
            .remove(&pipeline_id)
            .map(|watch| watch.target.label)
    }

    /// Stops every GitLab watch. Returns their labels, sorted.
    pub fn stop_gitlab_watches(&mut self) -> Vec<String> {
        let mut labels: Vec<String> = self
            .watches
            .extract_if(|_, watch| !watch.target.client.is_github)
            .map(|(_, watch)| watch.target.label)
            .collect();
        labels.sort();
        labels
    }

    /// Starts the polls due at `now`: of each watch with no poll in flight
    /// that was never polled or last polled `interval` ago.
    pub fn take_due_polls(
        &mut self,
        now: Instant,
        interval: Duration,
    ) -> impl Iterator<Item = DuePoll> + '_ {
        let polls_started = &mut self.polls_started;
        self.watches
            .iter_mut()
            .filter_map(move |(&pipeline_id, watch)| {
                let is_due = watch.poll_in_flight.is_none()
                    && watch
                        .last_poll
                        .is_none_or(|last| now.duration_since(last) >= interval);
                if !is_due {
                    return None;
                }
                *polls_started += 1;
                let number = PollNumber(*polls_started);
                watch.poll_in_flight = Some(number);
                watch.last_poll = Some(now);
                Some(DuePoll {
                    pipeline_id,
                    number,
                    project: watch.target.project.clone(),
                    client: watch.target.client.clone(),
                })
            })
    }

    /// Ends the poll `reply` answers, when its watch still waits for it.
    pub fn settle(&mut self, reply: PollReply) -> PollVerdict {
        let Entry::Occupied(mut entry) = self.watches.entry(reply.pipeline_id) else {
            return PollVerdict::NotWatched;
        };
        let watch = entry.get_mut();
        if watch.poll_in_flight != Some(reply.poll) {
            return PollVerdict::NotWatched;
        }
        watch.poll_in_flight = None;
        match reply.result {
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
            project_pick: None,
        }
    }

    fn target(pipeline_id: u64) -> WatchTarget {
        WatchTarget {
            project: "group/project".to_string(),
            label: watch_label("Pipeline", pipeline_id, "main"),
            client: client(),
        }
    }

    fn watching(pipeline_id: u64) -> PipelineWatches {
        let mut watches = PipelineWatches::default();
        watches.watch(pipeline_id, target(pipeline_id));
        watches
    }

    fn due_ids(watches: &mut PipelineWatches, now: Instant) -> Vec<u64> {
        watches
            .take_due_polls(now, INTERVAL)
            .map(|poll| poll.pipeline_id)
            .collect()
    }

    fn start_poll(watches: &mut PipelineWatches, now: Instant) -> PollNumber {
        let polls: Vec<PollNumber> = watches
            .take_due_polls(now, INTERVAL)
            .map(|poll| poll.number)
            .collect();
        let [poll] = polls[..] else {
            panic!("expected one due poll, got {polls:?}");
        };
        poll
    }

    fn reply(poll: PollNumber, result: Result<&str, &str>) -> PollReply {
        PollReply {
            pipeline_id: 7,
            poll,
            result: result.map(str::to_string).map_err(str::to_string),
        }
    }

    #[test]
    fn a_new_watch_polls_at_once_then_waits_the_interval_after_each_reply() {
        let start = Instant::now();
        let mut watches = watching(7);

        let poll = start_poll(&mut watches, start);
        assert_eq!(
            watches.settle(reply(poll, Ok("running"))),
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
            let poll = start_poll(&mut watches, Instant::now());

            assert_eq!(
                watches.settle(reply(poll, Ok(status))),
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
    fn a_pipeline_still_on_its_way_to_a_final_status_keeps_its_watch() {
        for status in [
            "pending",
            "created",
            "preparing",
            "waiting_for_resource",
            "waiting_for_callback",
            "scheduled",
            "canceling",
        ] {
            let mut watches = watching(7);
            let poll = start_poll(&mut watches, Instant::now());

            assert_eq!(
                watches.settle(reply(poll, Ok(status))),
                PollVerdict::KeepWatching,
                "{status}"
            );
        }
    }

    #[test]
    fn the_watch_gives_up_after_three_failed_polls_in_a_row() {
        let start = Instant::now();
        let mut watches = watching(7);
        for attempt in 0..2 {
            let poll = start_poll(&mut watches, start + INTERVAL * attempt);
            assert_eq!(
                watches.settle(reply(poll, Err("HTTP 502"))),
                PollVerdict::KeepWatching
            );
        }
        let poll = start_poll(&mut watches, start + INTERVAL * 2);

        assert_eq!(
            watches.settle(reply(poll, Err("404 Not Found"))),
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
        let results = [
            Err("HTTP 502"),
            Err("HTTP 502"),
            Ok("running"),
            Err("HTTP 502"),
            Err("HTTP 502"),
        ];
        for (attempt, result) in (0..).zip(results) {
            let poll = start_poll(&mut watches, start + INTERVAL * attempt);
            assert_eq!(
                watches.settle(reply(poll, result)),
                PollVerdict::KeepWatching
            );
        }
    }

    #[test]
    fn a_reply_after_unwatching_is_dropped() {
        let mut watches = watching(7);
        let poll = start_poll(&mut watches, Instant::now());
        assert_eq!(watches.unwatch(7).as_deref(), Some("Pipeline #7 on main"));

        assert_eq!(
            watches.settle(reply(poll, Ok("success"))),
            PollVerdict::NotWatched
        );
    }

    #[test]
    fn a_reply_to_the_poll_of_an_earlier_watch_leaves_the_new_watch_polling() {
        let start = Instant::now();
        let mut watches = watching(7);
        let earlier = start_poll(&mut watches, start);
        watches.unwatch(7);
        watches.watch(7, target(7));
        let current = start_poll(&mut watches, start);

        assert_eq!(
            watches.settle(reply(earlier, Err("HTTP 502"))),
            PollVerdict::NotWatched
        );
        assert_eq!(
            due_ids(&mut watches, start + INTERVAL * 10),
            Vec::<u64>::new()
        );
        assert_eq!(
            watches.settle(reply(current, Ok("running"))),
            PollVerdict::KeepWatching
        );
    }

    #[test]
    fn a_label_without_a_ref_names_only_the_pipeline() {
        assert_eq!(watch_label("Action", 42, ""), "Action #42");
    }
}
