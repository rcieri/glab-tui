//! How both backends run `glab`, `gh` and `git`: every call is logged to the
//! Terminal tab through `LoggedCommand`, and every `glab`/`gh` call takes a
//! `RATE_LIMITER` slot and is retried on a rate-limit error (local `git` reads
//! take no slot).
//!
//! * `run` / `run_capped` (bounded stdout) and `run_concurrent` (indexed
//!   parallel requests) read output through `bounded_output::output_bounded`.
//! * `raw_api` (`<program> api [-X <method>] [--input -] <endpoint>`) runs
//!   through `subprocess::output`.
//! * `run_secret` runs a call that reads a secret on stdin or prints one: the
//!   Terminal tab logs it without either, and the entry cannot be re-run.
//! * `open_url` runs `git web--browse` (logged, no timeout or rate-limit slot).
//! * `open_with_cli` has the CLI open a page itself, with the backend's web
//!   flag (`-w` for glab, `--web` for gh).
//! * `CliRunner::git()` builds the runner for `git`; each backend holds one in
//!   its `cli` field.

use anyhow::Result;
use tokio::process::Command;
use tokio::task::JoinSet;

use super::bounded_output::{CapturedStdout, output_bounded};
use super::logged_command::{ChildOutput, CommandFailed, LoggedCommand};
use crate::command_log::{Invocation, Program, TerminalCommandSender};
use crate::secret::SecretText;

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

    /// Runs a call that handles a secret: `stdin` is written to the child's
    /// stdin and the secret the child prints is returned. The Terminal tab
    /// logs the call without either, and its entry cannot be re-run. stderr
    /// is logged and returned in errors with the stdin secret replaced.
    pub(crate) async fn run_secret(
        &self,
        args: &[&str],
        stdin: Option<&SecretText>,
        desc: &str,
    ) -> Result<SecretText> {
        super::rate_limit::execute_with_retry(|| self.run_secret_once(args, stdin, desc)).await
    }

    async fn run_secret_once(
        &self,
        args: &[&str],
        stdin: Option<&SecretText>,
        desc: &str,
    ) -> Result<SecretText> {
        let binary = self.program.binary();
        let logged =
            LoggedCommand::start(desc, Invocation::new(self.program, args)).without_replay();
        let output = super::subprocess::output(
            Command::new(binary).args(args),
            stdin.map(|secret| secret.expose().as_bytes()),
        )
        .await;
        let output = match output {
            Ok(output) => output,
            Err(e) => {
                logged.finish(self.tx(), format!("Failed: {e}"), ChildOutput::NOT_STARTED);
                return Err(e);
            }
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stdin.map_or_else(|| stderr.to_string(), |secret| secret.redact_in(&stderr));
        let child_output = ChildOutput {
            exit_code: output.status.code(),
            stdout: &[],
            stderr: stderr.as_bytes(),
        };
        if !output.status.success() {
            let reason = logged.failure_reason(&child_output);
            logged.finish(self.tx(), format!("Failed: {reason}"), child_output);
            anyhow::bail!("{binary} command failed: {reason}");
        }
        logged.finish(self.tx(), "Success".to_string(), child_output);
        let printed = String::from_utf8(output.stdout)
            .map_err(|_| anyhow::anyhow!("{binary} printed text that is not UTF-8"))?;
        Ok(SecretText::new(printed))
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// `git stripspace` prints what it reads, so the secret is on both sides
    /// of the call.
    #[tokio::test]
    async fn run_secret_returns_what_the_call_prints_and_logs_none_of_it() {
        let (sender, mut entries) = tokio::sync::mpsc::unbounded_channel();
        let mut runner = CliRunner::new(Program::Git);
        runner.set_tx(TerminalCommandSender::new(move |entry| {
            let _ = sender.send(entry);
        }));
        let secret = SecretText::new("s3cret-value\n".to_string());

        let printed = runner
            .run_secret(&["stripspace"], Some(&secret), "Saving Variable K")
            .await
            .expect("git stripspace runs");

        assert_eq!(printed.expose(), "s3cret-value\n");
        let entry = entries.try_recv().expect("the call is logged");
        assert_eq!(entry.command, "SAVING VARIABLE K: git stripspace");
        assert_eq!(entry.status, "Success");
        assert_eq!(entry.execution.stdout, "");
        assert_eq!(entry.execution.stderr, "");
        assert_eq!(entry.execution.invocation, None);
    }
}
