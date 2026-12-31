//! `PipelineJobs`, the jobs of the pipelines the Pipelines tab and the MR list
//! show, for the `Stages` dots, the MR list's Pipeline cell and the pipeline
//! inspector. The rows of the Jobs tab are its own.
//!
//! It is the only writer of that state. Each pipeline has one record, shared
//! by both lists: the status each list last fetched, and jobs that are exactly
//! one of not loaded, requested, held or failed.
//!
//! | call | jobs |
//! |---|---|
//! | `see` a changed status | not loaded |
//! | `see` a finished status over jobs in progress | not loaded |
//! | `see` the same status | kept, but failed becomes not loaded |
//! | `forget` | not loaded |
//! | `request_missing` | requested if they were not loaded, else kept |
//! | `begin_opening` | kept |
//! | `settle` with jobs | held, unless the reply is outdated |
//! | `settle` a failure | failed if the request is the current one, else kept |
//!
//! `see` compares a status with the last one *the same list* fetched. The
//! lists refresh separately and may differ for long, so a difference between
//! them must not empty the record, or they would set off fetches in turns.
//! Only the first status a list fetches of a pipeline is compared with the
//! other list's, once. Only fetched statuses count, not the ones a retry or a
//! cancel puts on a row before the host confirms it.
//!
//! A list can miss a rerun the other one saw, or that began on the Jobs tab.
//! So a finished status from either list also empties a record whose jobs are
//! still in progress. Jobs that never finish cost one request per refresh.
//!
//! A rerun that starts and ends between two refreshes, seen by no list and
//! with the outcome of the run before it, goes unnoticed: the jobs of the
//! earlier run stay.
//!
//! Requests are numbered through the session. Whatever empties a record
//! outdates every request begun so far, so a late reply cannot put back what
//! was emptied, even when the status is the old one again.
//!
//! A failure stays until a list that shows the pipeline is fetched, because
//! `fetch::prefetch_highlighted` asks after nearly every event, the failed
//! reply included.
//!
//! # Pipelines Tab
//!
//! - `Enter` descends into a pipeline, so the inspector is opened with
//!   `toggle_preview` (`i`). `build_pipeline_document` shows the triggering
//!   commit, a red `Failed Jobs` count, and `InspectorContent::PipelineStages`
//!   lists each failed job with `Job::failure_reason` (`script_failure` ->
//!   `script failure` on GitLab; timeout or first failed step via
//!   `github_job_failure_reason` on GitHub).
//! - Code that fetches pipeline statuses passes them to `PipelineJobs::see`,
//!   a mutation that reruns jobs sends `Event::JobsChanged`, and both then run
//!   `App::sync_cached_jobs`. Optimistic statuses are never passed to `see`.
//! - `r` and `R` share `spawn_pipeline_retry` (`PipelineRetry::Pipeline` /
//!   `FailedJobs`) in `handlers::tabs`: `gh run rerun --failed` on GitHub; on
//!   GitLab, lists failed jobs and retries each one (since pipeline retry also
//!   reruns canceled jobs).
//! - `s` steps the Pipelines `Status` column filter through
//!   `PIPELINE_STATUS_FILTER_CYCLE` with `App::cycle_pipeline_status_filter`
//!   (reusing `column_filters`).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::domain::dashboard::PipelineOutcome;
use crate::domain::pipelines::{Job, Pipeline};

/// A list that shows pipelines and fetches their statuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusList {
    /// The Pipelines tab, on every level of the descent.
    Pipelines,
    /// The MR list, which shows each MR's head pipeline.
    MergeRequests,
}

/// One fetch of a pipeline's jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobsRequest {
    pipeline_id: u64,
    number: u64,
}

#[derive(Debug, Default)]
pub struct PipelineJobs {
    records: HashMap<u64, Record>,
    /// How many requests began, the last one's number.
    requests_begun: u64,
}

#[derive(Debug)]
struct Record {
    last_seen: LastSeen,
    /// Replies to this request and earlier ones are outdated: they were read
    /// before the record was last emptied, or are not newer than the jobs held.
    outdated_through: u64,
    jobs: Jobs,
}

#[derive(Debug)]
enum Jobs {
    NotLoaded,
    /// The number of the current request.
    Requested(u64),
    Held(Vec<Job>),
    Failed,
}

/// The status each list last fetched for a pipeline.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct LastSeen {
    pipelines: Option<String>,
    merge_requests: Option<String>,
}

impl LastSeen {
    /// Records the status `list` fetched, and returns whether it changed.
    fn update(&mut self, list: StatusList, status: &str) -> bool {
        let (own, other) = match list {
            StatusList::Pipelines => (&mut self.pipelines, &self.merge_requests),
            StatusList::MergeRequests => (&mut self.merge_requests, &self.pipelines),
        };
        let changed = own
            .as_ref()
            .or(other.as_ref())
            .is_some_and(|before| before != status);
        *own = Some(status.to_string());
        changed
    }

    fn is_empty(&self) -> bool {
        self.pipelines.is_none() && self.merge_requests.is_none()
    }
}

impl Record {
    fn new(requests_begun: u64) -> Self {
        Self {
            last_seen: LastSeen::default(),
            outdated_through: requests_begun,
            jobs: Jobs::NotLoaded,
        }
    }

    fn empty(&mut self, requests_begun: u64) {
        self.jobs = Jobs::NotLoaded;
        self.outdated_through = requests_begun;
    }

    /// Whether the jobs held were read before the pipeline stopped with
    /// `status`: one of them is still in progress. A `manual` pipeline stops
    /// at a manual job, so once that one is held, the jobs that wait behind it
    /// do not count.
    fn holds_jobs_read_before(&self, status: &str) -> bool {
        let Jobs::Held(jobs) = &self.jobs else {
            return false;
        };
        let is_in_progress =
            |status: &str| PipelineOutcome::of(status) == PipelineOutcome::InProgress;
        let stops_at_a_held_job =
            status == "manual" && jobs.iter().any(|job| job.status() == "manual");
        let waits =
            |job: &Job| stops_at_a_held_job && matches!(job.status(), "created" | "scheduled");
        !is_in_progress(status)
            && jobs
                .iter()
                .any(|job| is_in_progress(job.status()) && !waits(job))
    }
}

/// A pipeline's jobs in the disk cache, with the statuses they belong to.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SavedJobs {
    last_seen: LastSeen,
    jobs: Vec<Job>,
}

impl PipelineJobs {
    /// The jobs held for `pipeline_id`.
    pub fn get(&self, pipeline_id: u64) -> Option<&[Job]> {
        match &self.records.get(&pipeline_id)?.jobs {
            Jobs::Held(jobs) => Some(jobs),
            _ => None,
        }
    }

    /// Whether the jobs of `pipeline_id` are being fetched.
    pub fn is_requested(&self, pipeline_id: u64) -> bool {
        self.records
            .get(&pipeline_id)
            .is_some_and(|record| matches!(record.jobs, Jobs::Requested(_)))
    }

    /// Whether the last fetch of the jobs of `pipeline_id` failed.
    pub fn has_failed(&self, pipeline_id: u64) -> bool {
        self.records
            .get(&pipeline_id)
            .is_some_and(|record| matches!(record.jobs, Jobs::Failed))
    }

    /// Takes in the statuses of the pipelines `list` just fetched. A pipeline
    /// named twice counts with its first status.
    pub fn see<'a>(&mut self, list: StatusList, fetched: impl IntoIterator<Item = &'a Pipeline>) {
        let mut named = HashSet::new();
        for pipeline in fetched {
            if !named.insert(pipeline.id()) {
                continue;
            }
            let requests_begun = self.requests_begun;
            let record = self.record_mut(pipeline.id());
            let changed = record.last_seen.update(list, pipeline.status());
            if changed || record.holds_jobs_read_before(pipeline.status()) {
                record.empty(requests_begun);
            } else if matches!(record.jobs, Jobs::Failed) {
                record.jobs = Jobs::NotLoaded;
            }
        }
    }

    /// Forgets the jobs of `pipeline_id`, which may have changed while its
    /// status stayed the same.
    pub fn forget(&mut self, pipeline_id: u64) {
        if let Some(record) = self.records.get_mut(&pipeline_id) {
            record.empty(self.requests_begun);
        }
    }

    /// Begins the request for the jobs of `pipeline_id`. `None` unless they
    /// are missing: neither held, on their way nor failed.
    pub fn request_missing(&mut self, pipeline_id: u64) -> Option<JobsRequest> {
        let is_missing = self
            .records
            .get(&pipeline_id)
            .is_none_or(|record| matches!(record.jobs, Jobs::NotLoaded));
        if !is_missing {
            return None;
        }
        let request = self.begin_opening(pipeline_id);
        self.record_mut(pipeline_id).jobs = Jobs::Requested(request.number);
        Some(request)
    }

    /// Numbers the fetch that opens `pipeline_id` on the Jobs tab, whose jobs
    /// `settle` takes too. What the record has stays, since the opening may
    /// list child pipelines instead, fail, or be superseded without a reply.
    pub fn begin_opening(&mut self, pipeline_id: u64) -> JobsRequest {
        self.record_mut(pipeline_id);
        self.requests_begun += 1;
        JobsRequest {
            pipeline_id,
            number: self.requests_begun,
        }
    }

    /// Applies the reply to `request`, `None` when the fetch failed. Returns
    /// whether it brought jobs that are now held.
    pub fn settle(&mut self, request: JobsRequest, reply: Option<Vec<Job>>) -> bool {
        let Some(record) = self.records.get_mut(&request.pipeline_id) else {
            return false;
        };
        match reply {
            Some(jobs) if request.number > record.outdated_through => {
                record.jobs = Jobs::Held(jobs);
                record.outdated_through = request.number;
                true
            }
            None if matches!(record.jobs, Jobs::Requested(current) if current == request.number) => {
                record.jobs = Jobs::Failed;
                false
            }
            _ => false,
        }
    }

    /// Drops the records of the pipelines not in `listed`, the ids either list
    /// shows, and with them the replies in flight.
    pub fn drop_unlisted(&mut self, listed: &HashSet<u64>) {
        self.records.retain(|id, _| listed.contains(id));
    }

    /// Forgets every pipeline, for a new scope. Request numbers keep counting.
    pub fn reset(&mut self) {
        self.records.clear();
    }

    /// The jobs held for the `limit` newest pipelines, for the disk cache.
    /// Pipeline ids only grow, so the highest ids are the newest.
    pub fn saved(&self, limit: usize) -> HashMap<u64, SavedJobs> {
        let mut held: Vec<(u64, &LastSeen, &Vec<Job>)> = self
            .records
            .iter()
            .filter_map(|(&id, record)| match &record.jobs {
                Jobs::Held(jobs) => Some((id, &record.last_seen, jobs)),
                _ => None,
            })
            .collect();
        held.sort_unstable_by_key(|&(id, ..)| std::cmp::Reverse(id));
        held.into_iter()
            .take(limit)
            .map(|(id, last_seen, jobs)| {
                let saved = SavedJobs {
                    last_seen: last_seen.clone(),
                    jobs: jobs.clone(),
                };
                (id, saved)
            })
            .collect()
    }

    /// Replaces every record with the jobs of the disk cache. They are held
    /// until a list shows another status than the saved one. An entry without
    /// a status is left out.
    pub fn restore(&mut self, saved: HashMap<u64, SavedJobs>) {
        self.records = saved
            .into_iter()
            .filter(|(_, saved)| !saved.last_seen.is_empty())
            .map(|(id, saved)| {
                let record = Record {
                    last_seen: saved.last_seen,
                    outdated_through: self.requests_begun,
                    jobs: Jobs::Held(saved.jobs),
                };
                (id, record)
            })
            .collect();
    }

    fn record_mut(&mut self, pipeline_id: u64) -> &mut Record {
        self.records
            .entry(pipeline_id)
            .or_insert_with(|| Record::new(self.requests_begun))
    }

    #[cfg(test)]
    pub fn current_request(&self, pipeline_id: u64) -> Option<JobsRequest> {
        match self.records.get(&pipeline_id)?.jobs {
            Jobs::Requested(number) => Some(JobsRequest {
                pipeline_id,
                number,
            }),
            _ => None,
        }
    }

    /// Holds `jobs` for `pipeline_id` as if a request had just listed them.
    #[cfg(test)]
    pub fn hold(&mut self, pipeline_id: u64, jobs: Vec<Job>) {
        let request = self.begin_opening(pipeline_id);
        assert!(self.settle(request, Some(jobs)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipeline(id: u64, status: &str) -> Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": status, "ref": "main", "updated_at": ""
        }))
        .expect("pipeline fixture")
    }

    fn job(id: u64) -> Job {
        serde_json::from_value(serde_json::json!({
            "id": id, "status": "failed", "stage": "test", "name": "unit"
        }))
        .expect("job fixture")
    }

    fn held(jobs: &PipelineJobs, pipeline_id: u64) -> Option<Vec<u64>> {
        jobs.get(pipeline_id)
            .map(|jobs| jobs.iter().map(Job::id).collect())
    }

    #[test]
    fn a_list_that_first_shows_a_pipeline_with_another_status_empties_it_once() {
        let mut jobs = PipelineJobs::default();
        jobs.see(StatusList::MergeRequests, [&pipeline(7, "failed")]);
        jobs.hold(7, vec![job(70)]);

        jobs.see(StatusList::Pipelines, [&pipeline(7, "success")]);
        assert_eq!(held(&jobs, 7), None);
        jobs.hold(7, vec![job(71)]);

        jobs.see(StatusList::MergeRequests, [&pipeline(7, "failed")]);
        jobs.see(StatusList::Pipelines, [&pipeline(7, "success")]);
        assert_eq!(held(&jobs, 7), Some(vec![71]));
    }

    #[test]
    fn one_fetch_naming_a_pipeline_with_two_statuses_keeps_its_jobs() {
        let mut jobs = PipelineJobs::default();
        let fetched = [pipeline(7, "failed"), pipeline(7, "running")];
        jobs.see(StatusList::MergeRequests, &fetched);
        jobs.hold(7, vec![job(70)]);

        jobs.see(StatusList::MergeRequests, &fetched);

        assert_eq!(held(&jobs, 7), Some(vec![70]));
    }

    #[test]
    fn the_newer_of_an_opening_and_a_prefetch_wins_in_either_order() {
        let mut jobs = PipelineJobs::default();
        let opening = jobs.begin_opening(7);
        let prefetch = jobs.request_missing(7).expect("the jobs are missing");

        assert!(jobs.settle(opening, Some(vec![job(70)])));
        assert!(jobs.settle(prefetch, Some(vec![job(71)])));
        assert!(!jobs.settle(opening, Some(vec![job(70)])));

        assert_eq!(held(&jobs, 7), Some(vec![71]));
    }

    #[test]
    fn a_prefetch_that_fails_after_the_opening_brought_jobs_keeps_them() {
        let mut jobs = PipelineJobs::default();
        let prefetch = jobs.request_missing(7).expect("the jobs are missing");
        let opening = jobs.begin_opening(7);
        jobs.settle(opening, Some(vec![job(70)]));

        jobs.settle(prefetch, None);

        assert_eq!(held(&jobs, 7), Some(vec![70]));
        assert!(!jobs.has_failed(7));
    }

    #[test]
    fn a_dropped_record_takes_no_reply_even_when_the_pipeline_is_listed_again() {
        let mut jobs = PipelineJobs::default();
        let request = jobs.request_missing(7).expect("the jobs are missing");
        jobs.drop_unlisted(&HashSet::new());
        assert!(!jobs.settle(request, Some(vec![job(70)])));

        jobs.see(StatusList::Pipelines, [&pipeline(7, "failed")]);

        assert!(!jobs.settle(request, Some(vec![job(70)])));
        assert_eq!(held(&jobs, 7), None);
    }

    #[test]
    fn a_saved_entry_without_a_status_is_not_loaded() {
        let saved = serde_json::from_str(
            r#"{"7":{"jobs":[{"id":70,"status":"failed","stage":"test","name":"unit"}]}}"#,
        )
        .expect("an entry without a status reads");
        let mut jobs = PipelineJobs::default();

        jobs.restore(saved);

        assert_eq!(held(&jobs, 7), None);
        assert!(jobs.request_missing(7).is_some());
    }

    #[test]
    fn only_held_jobs_are_saved() {
        let mut jobs = PipelineJobs::default();
        let listed = [7, 8, 9, 10].map(|id| pipeline(id, "failed"));
        jobs.see(StatusList::Pipelines, &listed);
        jobs.hold(7, vec![job(70)]);
        jobs.request_missing(8);
        let failing = jobs.request_missing(9).expect("the jobs are missing");
        jobs.settle(failing, None);

        let saved: Vec<u64> = jobs.saved(100).into_keys().collect();

        assert_eq!(saved, [7]);
    }
}
