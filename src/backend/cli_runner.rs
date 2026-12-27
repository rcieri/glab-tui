//! How both backends run `glab`, `gh` and `git`: every call is logged to the
//! Terminal tab through `LoggedCommand`, and every `glab`/`gh` call takes a
//! `RATE_LIMITER` slot and is retried on a rate-limit error (local `git` reads
//! take no slot).
//!
//! * `run` / `run_capped` (bounded stdout) and `run_concurrent` (indexed
//!   parallel requests) read output through `bounded_output::output_bounded`.
//! * `run_to_file` streams stdout through `bounded_output::output_into_file`
//!   into a temporary file beside its target, renamed over the target only
//!   once the call succeeded within its limit, so a failed, cut or dropped
//!   call leaves no partial file. It is logged as a success only once the
//!   target is saved.
//! * `raw_api` (`<program> api [-X <method>] [--input -] <endpoint>`) runs
//!   through `subprocess::output`.
//! * `open_url` runs `git web--browse` (logged, no timeout or rate-limit slot).
//! * `open_with_cli` has the CLI open a page itself, with the backend's web
//!   flag (`-w` for glab, `--web` for gh).
//! * `CliRunner::git()` builds the runner for `git`; each backend holds one in
//!   its `cli` field.

use anyhow::{Context, Result};
use std::path::Path;
use tokio::process::Command;
use tokio::task::JoinSet;

use super::bounded_output::{CapturedStdout, output_bounded, output_into_file};
use super::logged_command::{ChildOutput, CommandFailed, LoggedCommand};
use crate::command_log::{Invocation, Program, TerminalCommandSender};

/// What `CliRunner::run_to_file` left at its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SavedOutput {
    Saved,
    /// The command wrote more than the limit, so nothing was saved.
    TooLarge,
}

#[derive(Clone, Debug)]
pub struct CliRunner {
    program: Program,
    tx: Option<TerminalCommandSender>,
}

impl CliRunner {
    pub(crate) fn new(program: Program) -> Self {
        Self { program, tx: None }
    }

    pub(crate) fn set_tx(&mut self, tx: TerminalCommandSender) {
        self.tx = Some(tx);
    }

    pub(crate) fn tx(&self) -> Option<&TerminalCommandSender> {
        self.tx.as_ref()
    }

    /// The same Terminal tab, running `git` in the working directory.
    pub(crate) fn git(&self) -> Self {
        Self {
            program: Program::Git,
            tx: self.tx.clone(),
        }
    }

    pub(crate) async fn run(&self, args: &[&str], desc: &str) -> Result<String> {
        let stdout = self.run_bounded(args, desc, None, |_| false).await?;
        Ok(String::from_utf8(stdout.bytes)?)
    }

    /// `run` keeping at most `max_stdout_bytes` of the output.
    pub(crate) async fn run_capped(
        &self,
        args: &[&str],
        desc: &str,
        max_stdout_bytes: usize,
    ) -> Result<CapturedStdout> {
        self.run_bounded(args, desc, Some(max_stdout_bytes), |_| false)
            .await
    }

    /// `run` that also returns what a failed call printed when
    /// `keeps_failed_stdout` accepts it, such as a GraphQL reply carrying
    /// `data` beside its errors. The call is logged as failed either way.
    pub(crate) async fn run_keeping_failed_stdout(
        &self,
        args: &[&str],
        desc: &str,
        keeps_failed_stdout: fn(&[u8]) -> bool,
    ) -> Result<String> {
        let stdout = self
            .run_bounded(args, desc, None, keeps_failed_stdout)
            .await?;
        Ok(String::from_utf8(stdout.bytes)?)
    }

    async fn run_bounded(
        &self,
        args: &[&str],
        desc: &str,
        max_stdout_bytes: Option<usize>,
        keeps_failed_stdout: fn(&[u8]) -> bool,
    ) -> Result<CapturedStdout> {
        if !self.is_api_client() {
            return self
                .run_once(args, desc, max_stdout_bytes, keeps_failed_stdout)
                .await;
        }
        super::rate_limit::execute_with_retry(|| {
            self.run_once(args, desc, max_stdout_bytes, keeps_failed_stdout)
        })
        .await
    }

    /// Local `git` reads reach no API, so they take no rate-limit slot.
    fn is_api_client(&self) -> bool {
        self.program != Program::Git
    }

    async fn run_once(
        &self,
        args: &[&str],
        desc: &str,
        max_stdout_bytes: Option<usize>,
        keeps_failed_stdout: fn(&[u8]) -> bool,
    ) -> Result<CapturedStdout> {
        let binary = self.program.binary();
        let logged = LoggedCommand::start(desc, Invocation::new(self.program, args));
        let output = match output_bounded(Command::new(binary).args(args), max_stdout_bytes).await {
            Ok(output) => output,
            Err(e) => {
                logged.finish(self.tx(), format!("Failed: {e}"), ChildOutput::NOT_STARTED);
                return Err(e.into());
            }
        };
        if output.succeeded() {
            logged.finish(self.tx(), "Success".to_string(), output.child_output());
            Ok(output.stdout)
        } else {
            let child_output = output.child_output();
            let reason = logged.failure_reason(&child_output);
            logged.finish(self.tx(), format!("Failed: {reason}"), child_output);
            if keeps_failed_stdout(&output.stdout.bytes) {
                return Ok(output.stdout);
            }
            Err(CommandFailed(format!("{binary} command failed: {reason}")).into())
        }
    }

    /// `run` writing stdout to `target` instead of returning it, at most
    /// `max_stdout_bytes` of it. `target` is absolute: a repository switch
    /// moves the process's directory while the call waits for its turn.
    pub(crate) async fn run_to_file(
        &self,
        args: &[&str],
        desc: &str,
        target: &Path,
        max_stdout_bytes: u64,
    ) -> Result<SavedOutput> {
        super::rate_limit::execute_with_retry(|| {
            self.run_to_file_once(args, desc, target, max_stdout_bytes)
        })
        .await
    }

    async fn run_to_file_once(
        &self,
        args: &[&str],
        desc: &str,
        target: &Path,
        max_stdout_bytes: u64,
    ) -> Result<SavedOutput> {
        let dir = match target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => std::path::PathBuf::from("."),
        };
        let partial = tokio::task::spawn_blocking(move || partial_file_in(&dir))
            .await?
            .with_context(|| format!("creating a temporary file for {}", target.display()))?;
        let mut file = tokio::fs::File::from_std(partial.as_file().try_clone()?);

        let binary = self.program.binary();
        let logged = LoggedCommand::start(desc, Invocation::new(self.program, args));
        let output =
            match output_into_file(Command::new(binary).args(args), &mut file, max_stdout_bytes)
                .await
            {
                Ok(output) => output,
                Err(e) => {
                    logged.finish(self.tx(), format!("Failed: {e}"), ChildOutput::NOT_STARTED);
                    return Err(e.into());
                }
            };
        if !output.succeeded() {
            let child_output = output.child_output();
            let reason = logged.failure_reason(&child_output);
            logged.finish(self.tx(), format!("Failed: {reason}"), child_output);
            return Err(CommandFailed(format!("{binary} command failed: {reason}")).into());
        }
        let saved = if output.stdout.is_truncated {
            Ok(SavedOutput::TooLarge)
        } else {
            save_partial(file, partial, target)
                .await
                .map(|()| SavedOutput::Saved)
        };
        let status = match &saved {
            Ok(SavedOutput::Saved) => "Success".to_string(),
            Ok(SavedOutput::TooLarge) => {
                format!("Failed: the output is larger than {max_stdout_bytes} bytes")
            }
            Err(error) => format!("Failed: {error:#}"),
        };
        logged.finish(self.tx(), status, output.child_output());
        saved.map_err(|error| CommandFailed(format!("{error:#}")).into())
    }

    /// Runs every request concurrently and returns each response paired with
    /// the index of the request that produced it, in ascending index order.
    ///
    /// At most `MAX_CONCURRENT_REQUESTS` subprocesses run at once; beyond that
    /// the fetch degrades to waves rather than a subprocess storm. A task that
    /// panics or is cancelled yields an `Err` for its index rather than a
    /// silently missing response, so no caller can mistake it for a short
    /// page.
    pub(crate) async fn run_concurrent(
        &self,
        requests: Vec<Vec<String>>,
        desc: &str,
    ) -> Vec<(usize, Result<String>)> {
        let total = requests.len();
        let mut tasks = JoinSet::new();

        for (index, args) in requests.into_iter().enumerate() {
            let runner = self.clone();
            let desc = desc.to_string();
            tasks.spawn(async move {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                (index, runner.run(&args, &desc).await)
            });
        }

        let mut slots: Vec<Option<Result<String>>> = (0..total).map(|_| None).collect();
        let mut join_failure: Option<String> = None;
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((index, response)) => slots[index] = Some(response),
                // A panicked or cancelled task never reports its index; the empty
                // slot it leaves behind is filled in below.
                Err(e) => join_failure = Some(e.to_string()),
            }
        }

        slots
            .into_iter()
            .enumerate()
            .map(|(index, slot)| {
                let response = slot.unwrap_or_else(|| {
                    let cause = join_failure
                        .clone()
                        .unwrap_or_else(|| "task did not complete".to_string());
                    Err(anyhow::anyhow!("request {} failed: {}", index + 1, cause))
                });
                (index, response)
            })
            .collect()
    }

    /// `<program> api [-X <method>] [--input -] <endpoint>`, with `body`
    /// written to stdin when there is one.
    pub(crate) async fn raw_api(
        &self,
        endpoint: &str,
        method: &str,
        body: Option<&str>,
        desc: &str,
    ) -> Result<String> {
        super::rate_limit::execute_with_retry(|| self.raw_api_once(endpoint, method, body, desc))
            .await
    }

    async fn raw_api_once(
        &self,
        endpoint: &str,
        method: &str,
        body: Option<&str>,
        desc: &str,
    ) -> Result<String> {
        let binary = self.program.binary();
        let input = body.filter(|b| !b.is_empty());
        let mut args = vec!["api"];
        if method != "GET" {
            args.extend(["-X", method]);
        }
        if input.is_some() {
            args.extend(["--input", "-"]);
        }
        args.push(endpoint);
        let logged =
            LoggedCommand::start(desc, Invocation::new(self.program, &args).with_stdin(input));

        let output =
            super::subprocess::output(Command::new(binary).args(&args), input.map(str::as_bytes))
                .await;
        match output {
            Ok(out) if out.status.success() => {
                logged.finish(self.tx(), "Success".to_string(), (&out).into());
                Ok(String::from_utf8(out.stdout)?)
            }
            Ok(out) => {
                let child_output = ChildOutput::from(&out);
                let reason = logged.failure_reason(&child_output);
                logged.finish(self.tx(), format!("Failed: {reason}"), child_output);
                Err(CommandFailed(format!("{binary} api failed: {reason}")).into())
            }
            Err(e) => {
                logged.finish(self.tx(), format!("Failed: {e}"), ChildOutput::NOT_STARTED);
                Err(e)
            }
        }
    }

    /// `<subcommand> [-R <project>] <web flag>`, logged under `label`. The web
    /// flag is `-w` for glab and `--web` for gh; the git runner has none and
    /// fails. An empty `project` leaves out `-R`.
    pub(crate) async fn open_with_cli(
        &self,
        subcommand: &[&str],
        project: &str,
        label: &str,
    ) -> Result<()> {
        let web_flag = match self.program {
            Program::Glab => "-w",
            Program::Gh => "--web",
            Program::Git => anyhow::bail!("git has no page to open"),
        };
        let mut args = subcommand.to_vec();
        if !project.is_empty() {
            args.extend(["-R", project]);
        }
        args.push(web_flag);
        self.run(&args, label).await.map(|_| ())
    }

    /// Opens `url` in the user's browser via `git web--browse`, logged under
    /// `label`. Always returns Ok: a browser helper that fails or exits
    /// non-zero is recorded in that log entry instead.
    pub(crate) async fn open_url(&self, url: &str, label: &str) -> Result<()> {
        let args = ["web--browse", url];
        let logged = LoggedCommand::start(label, Invocation::new(Program::Git, &args));
        let output = Command::new(Program::Git.binary())
            .args(args)
            .output()
            .await;
        let (status, child_output) = match &output {
            Ok(out) if out.status.success() => ("Success".to_string(), ChildOutput::from(out)),
            Ok(out) => {
                let child_output = ChildOutput::from(out);
                let reason = logged.failure_reason(&child_output);
                (format!("Failed: {reason}"), child_output)
            }
            Err(error) => (format!("Failed: {error}"), ChildOutput::NOT_STARTED),
        };
        logged.finish(self.tx(), status, child_output);
        Ok(())
    }
}

/// Syncs `partial`, written through `file`, and renames it over `target`.
async fn save_partial(
    file: tokio::fs::File,
    partial: tempfile::NamedTempFile,
    target: &Path,
) -> Result<()> {
    let saving = || format!("saving {}", target.display());
    file.sync_all().await.with_context(saving)?;
    drop(file);
    let target_path = target.to_path_buf();
    tokio::task::spawn_blocking(move || partial.persist(target_path))
        .await?
        .map_err(|failed| failed.error)
        .with_context(saving)?;
    Ok(())
}

/// An empty file in `dir` that deletes itself when dropped unpersisted.
fn partial_file_in(dir: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".glab-tui-").suffix(".part");
    // tempfile creates files 0600. Asking for 0666 before the umask, as
    // `File::create` does, gives the saved file the usual mode.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    builder.tempfile_in(dir)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// A `git` runner and the statuses it logs.
    fn logging_runner() -> (CliRunner, std::sync::mpsc::Receiver<String>) {
        let (statuses, logged) = std::sync::mpsc::channel();
        let mut runner = CliRunner::new(Program::Git);
        runner.set_tx(TerminalCommandSender::new(move |entry| {
            let _ = statuses.send(entry.status);
        }));
        (runner, logged)
    }

    #[tokio::test]
    async fn run_to_file_logs_success_only_for_a_saved_file() {
        let dir = tempfile::tempdir().unwrap();
        let (runner, logged) = logging_runner();
        let taken = dir.path().join("taken");
        std::fs::create_dir(&taken).unwrap();

        let error = runner
            .run_to_file(&["--version"], "Saving", &taken, 1024)
            .await
            .unwrap_err();
        assert!(CommandFailed::caused(&error));
        let status = logged.try_recv().unwrap();
        assert_eq!(status, format!("Failed: {error}"));
        assert!(
            status.starts_with(&format!("Failed: saving {}: ", taken.display())),
            "the status names the target and the cause: {status}"
        );
        assert_eq!(
            status.matches("os error").count(),
            1,
            "the cause is named once: {status}"
        );

        let target = dir.path().join("version.txt");
        runner
            .run_to_file(&["--version"], "Saving", &target, 3)
            .await
            .unwrap();
        assert_eq!(
            logged.try_recv().unwrap(),
            "Failed: the output is larger than 3 bytes"
        );
        runner
            .run_to_file(&["--version"], "Saving", &target, 1024)
            .await
            .unwrap();
        assert_eq!(logged.try_recv().unwrap(), "Success");
        assert!(logged.try_recv().is_err(), "one row per call");
    }

    #[tokio::test]
    async fn run_to_file_saves_the_whole_output_at_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("version.txt");
        let saved = CliRunner::new(Program::Git)
            .run_to_file(&["--version"], "Saving", &target, 1024)
            .await
            .unwrap();
        assert_eq!(saved, SavedOutput::Saved);
        assert!(
            std::fs::read_to_string(&target)
                .unwrap()
                .starts_with("git version ")
        );
        assert_eq!(leftovers(dir.path()), vec!["version.txt"]);
    }

    #[tokio::test]
    async fn run_to_file_past_the_limit_or_failing_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("version.txt");
        let runner = CliRunner::new(Program::Git);

        let saved = runner
            .run_to_file(&["--version"], "Saving", &target, 3)
            .await
            .unwrap();
        assert_eq!(saved, SavedOutput::TooLarge);
        assert!(
            runner
                .run_to_file(&["no-such-git-command"], "Saving", &target, 1024)
                .await
                .is_err()
        );
        assert_eq!(leftovers(dir.path()), Vec::<String>::new());
    }
}
