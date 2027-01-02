//! `Event`, everything the main loop reacts to: terminal input, ticks and the
//! results of background tasks.
//!
//! What a task sends its result through decides when the result is dropped:
//!
//! - [`ScopedSender`], for a fetch of the current repository or group: once the
//!   scope changed.
//! - [`TabSender`], for a tab's list fetch: also once its request is no longer
//!   the tab's current one (see `tab_fetches`).
//! - The plain sender (`App::tx`), or [`ScopedSender::send_unscoped`] in a task
//!   that holds a scoped one, for the outcome of a mutation and for any result
//!   that must outlive a scope switch: never.

use crossterm::event::{self, Event as CrosstermEvent, KeyEvent, MouseEvent};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::command_log::TerminalCommandSender;

pub static PAUSED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub enum Event {
    /// The input thread's timer fired, at the given time. The periodic list
    /// and attribute refreshes are timed by it, and `App::last_tick` keeps
    /// it for the failed tabs' backoff (`TabFetches::fail` / `is_due`).
    Tick(Instant),
    /// A keypress read from the terminal, before key sequences are resolved.
    Key(KeyEvent),
    /// A key, or a completed key sequence, as `App::key_buffer` resolved it.
    KeyPress(crate::keybinding::KeyPress),
    Mouse(MouseEvent),
    Resize(u16, u16),
    /// The reply to a request of `App::pipeline_jobs`, `None` when the fetch
    /// failed. The rows of the Jobs tab arrive as `JobsTabFetched`.
    PipelineJobs(
        crate::pipeline_jobs::JobsRequest,
        Option<Vec<crate::domain::pipelines::Job>>,
    ),
    /// The children of the pipeline currently descended into, re-fetched:
    /// `None` when the fetch failed.
    ChildLevelFetched(
        crate::pipeline_descent::LevelRequest,
        Option<crate::domain::pipelines::ChildLevel>,
    ),
    /// What lies below a pipeline opened from the Pipelines tab.
    PipelineOpened {
        pipeline_id: u64,
        opening: crate::handlers::tabs::PipelineOpening,
        result: Result<crate::handlers::tabs::PipelineContents, String>,
    },
    /// The backend client for `scope`, built off the event loop because its
    /// backend detection runs `git` and `gh`/`glab auth status`.
    ClientReady {
        scope: crate::scope::Scope,
        result: Result<crate::domain::client::GitlabClient, String>,
    },
    /// Issues listed with the given state query.
    IssuesFetched(
        crate::domain::state_query::StateQuery,
        Vec<crate::domain::issues::Issue>,
    ),
    /// MRs/PRs listed with the given state query.
    MrsFetched(
        crate::domain::state_query::StateQuery,
        Vec<crate::domain::mr::MergeRequest>,
    ),
    PipelinesFetched(Vec<crate::domain::pipelines::Pipeline>),
    RunnersFetched(Vec<crate::domain::runners::Runner>),
    ReleasesFetched(Vec<crate::domain::releases::Release>),
    /// The options a selector asked for, tagged with the request it started
    /// so a reply for a selector that has since closed is dropped.
    SelectorItemsFetched {
        request: crate::notice::RequestTag,
        items: Result<Vec<String>, String>,
    },
    RepoAttributesFetched {
        labels: Vec<crate::domain::labels::Label>,
        members: Vec<String>,
    },
    ProjectAttributesFetched {
        project: String,
        labels: Vec<crate::domain::labels::Label>,
        members: Vec<String>,
        milestones: Vec<String>,
        branches: Vec<String>,
    },
    /// A tab's list refresh failed. Only list refreshes send it: over cached
    /// rows the handler shows the offline badge and drops the message.
    FetchFailed(crate::tab::Tab, String),
    /// The view is built off the event loop: parsing and highlighting a large
    /// diff takes seconds. `comments` fails on its own, leaving the diff
    /// viewable.
    DiffFetched {
        diff_view: Box<crate::app::DiffView>,
        comments: Result<Vec<crate::domain::mr::DiscussionNote>, String>,
        /// GitHub's viewed state of the PR's files; `None` when sync is off or
        /// on GitLab, `Err` when the fetch failed (local marks apply instead).
        viewed_files: Option<Result<Box<crate::domain::viewed_files::PrViewedFiles>, String>>,
        /// `App::viewed_settles` when the fetch started. A viewed-sync request
        /// settled since is newer than `viewed_files`, however late it arrives.
        fetched_at: crate::domain::viewed_files::SettleCount,
    },
    DiffFetchFailed(String),
    /// The debounce window of the GitHub "Viewed" sync of this pull request,
    /// named by its GraphQL node id, closed.
    ViewedSyncFlush(String),
    /// One GitHub "Viewed" sync request finished. `changes` maps paths to the
    /// viewed state that was sent, and `result` holds the ones GitHub refused,
    /// or `Err` when the reply carried no per-file result, whatever GitHub
    /// applied. The pull request is named by its GraphQL node id, since its
    /// number recurs across the projects of a group.
    ViewedFilesSynced {
        pull_request_id: String,
        changes: Vec<(String, bool)>,
        result: Result<Vec<crate::domain::viewed_files::RejectedViewedPath>, String>,
    },
    TodosFetched {
        notifications: Vec<crate::domain::notifications::Notification>,
    },
    TodoChanged(crate::domain::notifications::TodoChange, Result<(), String>),
    /// The comment or description behind GitHub notification `id`, read from
    /// `detail_api_path`.
    TodoDetailFetched {
        id: String,
        detail_api_path: String,
        result: Result<crate::domain::notifications::NotificationDetail, String>,
    },
    JobsTabFetched(u64, Vec<crate::domain::pipelines::Job>),
    /// The people picker's calls ran for the rows `sent`. `failed` holds the
    /// ones whose call failed.
    AssigneesSent {
        target: crate::people_picker::Assignable,
        sent: Vec<(String, u64)>,
        failed: Vec<crate::handlers::assign::FailedRow>,
    },
    CommandStarted(String),
    CommandCompleted(crate::tab::Tab, Result<CommandOutcome, String>),
    /// Non-error feedback from a background task, shown in the header bar.
    Notice(String),
    /// Checking an MR/PR head out in `worktree` finished: the notice to show,
    /// or why it failed.
    MrWorktreeCheckedOut {
        worktree: String,
        result: Result<String, WorktreeFailure>,
    },
    /// A custom command, run in the background or the foreground, finished all its runs.
    CustomCommandFinished(crate::handlers::custom_commands::RunReport),
    /// The editor opened for `purpose` closed. `text` is what it saved,
    /// trimmed, or `None` when it failed or saved nothing.
    EditorClosed {
        purpose: crate::effect::EditPurpose,
        text: Option<String>,
    },
    /// A read-only editor view could not be opened.
    ViewerFailed(String),
    /// A `glab`/`gh`/`git` call a backend finished.
    TerminalCommandLogged(Box<crate::command_log::TerminalCommand>),
    /// A command re-run from the Terminal tab finished; `row` is the entry
    /// logged when it started.
    CommandRerun {
        row: crate::command_log::LogRow,
        status: String,
        execution: Box<crate::command_log::Execution>,
    },
    /// The review the submit-review overlay posted on MR/PR `mr_iid`
    /// finished.
    ReviewSubmitted {
        mr_iid: u64,
        result: Result<(), String>,
    },
    MilestonesFetched(Vec<crate::domain::milestones::Milestone>),
    MilestoneIssuesFetched(u64, Vec<crate::domain::issues::Issue>),
    /// A job's whole log, read as log fetch `request` (the
    /// `App::job_trace_request` it started as).
    JobTraceFetched {
        job_id: u64,
        request: u64,
        result: Result<crate::domain::job_trace::JobTrace, String>,
    },
    /// What a followed job log gained since it was last read.
    JobTraceFollowed(u64, Result<crate::domain::job_trace::TraceUpdate, String>),
    /// The pipeline the Jobs tab shows, read again with its jobs and sent
    /// ahead of them for the tab's header.
    JobsPipelineFetched(Box<crate::domain::pipelines::Pipeline>),
    /// The last lines of a job's log, read for the Jobs pane's preview of
    /// the job with that id, which had `status` when they were requested.
    /// `request` is the `App::job_tail_request` the read started as.
    JobTailFetched {
        job_id: u64,
        request: u64,
        status: String,
        result: Result<Box<crate::domain::job_trace::LogTail>, String>,
    },
    /// What the log of the job with that id gained since the cursor of the
    /// tail the Jobs pane shows for it, read as tail read `request`.
    JobTailFollowed {
        job_id: u64,
        request: u64,
        result: Result<crate::domain::job_trace::TraceUpdate, String>,
    },
    MilestoneUpdated,
    MilestoneClosed,
    MilestoneReopened,
    MilestoneDeleted,
    ReleaseUpdated,
    ReleaseDeleted,
    IssueDeleted,
    MrDeleted,
    BranchesFetched(Vec<crate::domain::branches::Branch>),
    EnvironmentsFetched(Vec<crate::domain::deployments::Environment>),
    /// The lists a Dashboard refresh fetched have all reported through their
    /// own events.
    DashboardRefreshed,
    /// The repository's activity feed, read when the refresh plan asks for it.
    ContributionsFetched(Result<crate::domain::contributions::ContributionHistory, String>),
    DeploymentsFetched {
        environment: String,
        deployments: Vec<crate::domain::deployments::Deployment>,
    },
    /// The log of a deployment's job, fetched to open in the editor.
    DeploymentLogFetched {
        deployment_id: u64,
        result: Result<crate::domain::job_trace::JobTrace, String>,
    },
    /// Result of fetching MRs/PRs that close an issue. `Ok(vec![])` is
    /// legitimate (the issue has no closing MRs) and is not an error.
    RelatedMrsFetched {
        issue_iid: u64,
        result: Result<Vec<crate::domain::issues::RelatedMrRef>, String>,
    },
    /// Result of fetching issues closed by an MR/PR.
    MrRelatedIssuesFetched {
        mr_iid: u64,
        result: Result<Vec<crate::domain::mr::RelatedIssueRef>, String>,
    },
    /// Single item fetched by the "go to issue/MR by ID" prompt. `Ok` carries
    /// the item so the handler can insert it into the loaded set if absent.
    IssueFetched(u64, Result<Box<crate::domain::issues::Issue>, String>),
    MrFetched(u64, Result<Box<crate::domain::mr::MergeRequest>, String>),
    /// On-demand stack fetch for one GitHub PR. `Ok(None)` means the PR is not
    /// in a stack, `Err` is the API failure.
    PrStackFetched {
        pr_number: u64,
        project_path: String,
        result: Result<Option<crate::domain::mr::PrStack>, String>,
    },
    /// Batch stack positions for the PRs in `pr_numbers`, fetched only while the
    /// Stack column needs them. A queried PR absent from `stacks` is not stacked.
    PrStackSummariesFetched {
        project_path: String,
        pr_numbers: Vec<u64>,
        stacks: std::collections::HashMap<u64, crate::domain::mr::StackInfo>,
    },
    /// The merge methods `project` allows, read for an open merge dialog.
    MergeMethodsFetched {
        project: String,
        result: Result<crate::domain::mr::MergeMethods, String>,
    },
    /// A mutation that changed the jobs of these pipelines is done: forget
    /// their cached jobs.
    JobsChanged {
        pipeline_ids: Vec<u64>,
    },
    /// A mutation on `Tab` is done: refetch its list.
    RefreshAfterMutation(crate::tab::Tab),
    /// An optimistic pipeline retry/cancel failed; restore the row's prior status.
    PipelineStatusRevert {
        pipeline_id: u64,
        status: String,
    },
    /// An optimistic job retry/start/cancel failed; restore the row's prior status.
    JobStatusRevert {
        job_id: u64,
        status: String,
    },
    /// A poll of a pipeline watched with `w`: its status, or why the poll
    /// failed. Sent unscoped, since a watch outlives a scope switch.
    WatchedPipelinePolled(crate::pipeline_watch::PollReply),
    /// A background fetch result, tagged with the scope generation that was
    /// current when the fetch started. Built only by `ScopedSender`.
    Scoped(ScopeGeneration, Box<Event>),
    /// A reply of a tab's list fetch, tagged with the request it answers.
    /// `update` applies `reply` only while `request` is the tab's current
    /// request. Built only by `TabSender`.
    TabReply {
        tab: crate::tab::Tab,
        request: crate::tab_fetches::RequestId,
        reply: Box<Event>,
    },
}

/// What a command that succeeded did, which decides whether the lists it
/// may have changed are fetched again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    /// It changed data on the forge that the tab or the open diff shows.
    Mutated,
    /// It changed nothing glab-tui lists, such as opening a page in the
    /// browser.
    ReadOnly,
}

/// Why checking an MR/PR head out in a worktree failed.
#[derive(Clone, Debug)]
pub struct WorktreeFailure {
    pub message: String,
    /// A `glab`, `gh` or `git` call ran and failed, so its stderr is in the
    /// Terminal tab. A refusal made before any call has none to point at.
    pub failed_call_logged: bool,
}

impl CommandOutcome {
    /// The `CommandCompleted` result of a call that changes forge data.
    pub fn mutation(result: anyhow::Result<()>) -> Result<Self, String> {
        result.map(|()| Self::Mutated).map_err(|e| e.to_string())
    }

    /// The `CommandCompleted` result of a call that changes nothing listed.
    pub fn read_only(result: anyhow::Result<()>) -> Result<Self, String> {
        result.map(|()| Self::ReadOnly).map_err(|e| e.to_string())
    }
}

impl Event {
    /// Unwraps a `Scoped` event requested in the `current` generation and
    /// drops one requested before the last repository or group switch, so a
    /// slow fetch never lands in the scope that replaced it. Other events
    /// pass through.
    pub fn for_scope(self, current: ScopeGeneration) -> Option<Event> {
        match self {
            Event::Scoped(generation, event) if generation == current => Some(*event),
            Event::Scoped(..) => None,
            event => Some(event),
        }
    }
}

/// Counts repository/group switches. Two fetches started in the same
/// generation belong to the same scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScopeGeneration(u64);

impl ScopeGeneration {
    pub fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

/// The sending half handed to background fetches: every event it sends is
/// wrapped in `Event::Scoped` with the generation it was created for.
#[derive(Clone, Debug)]
pub struct ScopedSender {
    tx: mpsc::UnboundedSender<Event>,
    generation: ScopeGeneration,
}

impl ScopedSender {
    pub fn new(tx: mpsc::UnboundedSender<Event>, generation: ScopeGeneration) -> Self {
        Self { tx, generation }
    }

    pub fn send(&self, event: Event) -> Result<(), mpsc::error::SendError<Event>> {
        self.tx
            .send(Event::Scoped(self.generation, Box::new(event)))
    }

    /// Sends `event` untagged, so it lands after a scope switch too. For the
    /// outcome of a mutation, which settles its Terminal-tab row and reports
    /// its failure whatever scope is open by then.
    pub fn send_unscoped(&self, event: Event) -> Result<(), mpsc::error::SendError<Event>> {
        self.tx.send(event)
    }
}

/// The sending half handed to one list fetch of one tab: every event it
/// sends is wrapped in `Event::TabReply` with the fetch's request, then sent
/// through a `ScopedSender`. `App::tab_sender` begins the request.
#[derive(Clone, Debug)]
pub struct TabSender {
    scoped: ScopedSender,
    tab: crate::tab::Tab,
    request: crate::tab_fetches::RequestId,
}

impl TabSender {
    pub(crate) fn new(
        scoped: ScopedSender,
        tab: crate::tab::Tab,
        request: crate::tab_fetches::RequestId,
    ) -> Self {
        Self {
            scoped,
            tab,
            request,
        }
    }

    pub fn tab(&self) -> crate::tab::Tab {
        self.tab
    }

    pub fn request(&self) -> crate::tab_fetches::RequestId {
        self.request
    }

    pub fn send(&self, event: Event) -> Result<(), mpsc::error::SendError<Event>> {
        self.scoped.send(Event::TabReply {
            tab: self.tab,
            request: self.request,
            reply: Box::new(event),
        })
    }

    /// The scoped sender underneath, for an event that answers no tab
    /// request (the Dashboard's activity feed).
    pub(crate) fn scoped(&self) -> &ScopedSender {
        &self.scoped
    }
}

/// The sender the backend reports its CLI calls through: each entry goes onto
/// `tx` as `Event::TerminalCommandLogged`, in order with the events sent
/// there. Order matters: `App::log_cli_command` settles a finished entry onto
/// a running row of the same command, else stamps the latest running row, so
/// an entry that overtook or fell behind a `CommandStarted` stamps the wrong
/// row.
pub fn terminal_command_sender(tx: mpsc::UnboundedSender<Event>) -> TerminalCommandSender {
    TerminalCommandSender::new(move |entry| {
        let _ = tx.send(Event::TerminalCommandLogged(Box::new(entry)));
    })
}

#[derive(Debug)]
pub struct EventHandler {
    sender: mpsc::UnboundedSender<Event>,
    receiver: mpsc::UnboundedReceiver<Event>,
}

impl EventHandler {
    pub fn new(tick_rate: u64) -> Self {
        let tick_rate = Duration::from_millis(tick_rate);
        let (sender, receiver) = mpsc::unbounded_channel();
        let _sender = sender.clone();

        // A dedicated OS thread, not a tokio task: crossterm's poll and read
        // block, and on a runtime worker they would stall every task queued
        // behind them for up to the poll timeout.
        std::thread::spawn(move || {
            let mut last_tick = Instant::now();
            loop {
                if PAUSED.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                    last_tick = Instant::now();
                    continue;
                }

                let timeout = tick_rate
                    .checked_sub(last_tick.elapsed())
                    .unwrap_or_else(|| Duration::from_secs(0));
                let poll_timeout = std::cmp::min(timeout, Duration::from_millis(20));

                let Ok(has_event) = event::poll(poll_timeout) else {
                    break;
                };
                if has_event {
                    let Ok(raw) = event::read() else {
                        break;
                    };
                    let e = match raw {
                        CrosstermEvent::Key(e) => {
                            if e.kind == event::KeyEventKind::Press {
                                Event::Key(e)
                            } else {
                                continue;
                            }
                        }
                        CrosstermEvent::Mouse(e) => Event::Mouse(e),
                        CrosstermEvent::Resize(w, h) => Event::Resize(w, h),
                        _ => continue,
                    };
                    if _sender.send(e).is_err() {
                        break;
                    }
                }

                if last_tick.elapsed() >= tick_rate {
                    if _sender.send(Event::Tick(Instant::now())).is_err() {
                        break;
                    }
                    last_tick = Instant::now();
                }
            }
        });

        Self { sender, receiver }
    }

    pub fn sender(&self) -> mpsc::UnboundedSender<Event> {
        self.sender.clone()
    }

    pub async fn next(&mut self) -> Option<Event> {
        self.receiver.recv().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_command_sender_sends_each_entry_after_the_events_before_it() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let commands = terminal_command_sender(tx.clone());
        tx.send(Event::Resize(80, 24)).unwrap();
        commands.send(crate::command_log::TerminalCommand {
            command: "LIST: glab mr list".to_string(),
            ..Default::default()
        });

        assert!(matches!(rx.try_recv(), Ok(Event::Resize(80, 24))));
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::TerminalCommandLogged(entry)) if entry.command == "LIST: glab mr list"
        ));
    }

    fn received(
        rx: &mut mpsc::UnboundedReceiver<Event>,
        current: ScopeGeneration,
    ) -> Option<Event> {
        rx.try_recv().expect("an event was sent").for_scope(current)
    }

    #[test]
    fn result_sent_before_a_scope_switch_is_dropped() {
        let mut app = crate::app::App::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.scoped_sender(tx)
            .send(Event::IssuesFetched(
                crate::domain::state_query::StateQuery::All,
                Vec::new(),
            ))
            .expect("receiver is open");

        app.reset_on_scope_change();

        assert!(received(&mut rx, app.scope_generation).is_none());
    }

    #[test]
    fn result_sent_in_the_current_scope_is_unwrapped() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let current = ScopeGeneration::default().next();
        ScopedSender::new(tx, current)
            .send(Event::FetchFailed(
                crate::tab::Tab::Issues,
                "boom".to_string(),
            ))
            .expect("receiver is open");

        match received(&mut rx, current) {
            Some(Event::FetchFailed(crate::tab::Tab::Issues, message)) => {
                assert_eq!(message, "boom")
            }
            other => panic!("expected the unwrapped FetchFailed, got {other:?}"),
        }
    }

    #[test]
    fn unscoped_event_passes_through_any_generation() {
        let current = ScopeGeneration::default().next().next();
        assert!(matches!(
            Event::Tick(Instant::now()).for_scope(current),
            Some(Event::Tick(_))
        ));
    }
}
