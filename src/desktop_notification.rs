//! Desktop notifications through the platform's own notifier: `notify-send`
//! on Linux and the BSDs, `osascript` on macOS. A platform without one, or a
//! machine where it is not installed, gets no notification: callers announce
//! the same event in the TUI too.

use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// How long a notifier may run before it is killed. `notify-send` waits on
/// D-Bus, and an unresponsive session bus would otherwise keep it, and the
/// task awaiting it, alive for the rest of the session.
const NOTIFIER_TIMEOUT: Duration = Duration::from_secs(10);

/// The notifier call showing `summary` over `body`, or `None` on a platform
/// glab-tui knows no notifier for. Its output never reaches the TUI.
pub fn command(summary: &str, body: &str) -> Option<Command> {
    let mut command = notifier(summary, body)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Some(command)
}

/// Runs a notifier `command` built by `command`, killing it once it outlives
/// `NOTIFIER_TIMEOUT`. A notifier that cannot be started is ignored.
pub async fn show(command: Command) {
    run_within(command, NOTIFIER_TIMEOUT).await;
}

async fn run_within(mut command: Command, timeout: Duration) {
    let Ok(mut child) = command.kill_on_drop(true).spawn() else {
        return;
    };
    if tokio::time::timeout(timeout, child.wait()).await.is_err() {
        // Awaiting `kill` also reaps the child, so no zombie is left.
        let _ = child.kill().await;
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn notifier(summary: &str, body: &str) -> Option<Command> {
    let mut command = Command::new("notify-send");
    command.args(["--app-name=glab-tui", "--", summary, body]);
    Some(command)
}

#[cfg(target_os = "macos")]
fn notifier(summary: &str, body: &str) -> Option<Command> {
    // The texts are the script's arguments, so nothing in them is parsed as
    // AppleScript.
    let mut command = Command::new("osascript");
    command.args([
        "-e",
        "on run argv",
        "-e",
        "display notification (item 2 of argv) with title (item 1 of argv)",
        "-e",
        "end run",
        summary,
        body,
    ]);
    Some(command)
}

#[cfg(not(unix))]
fn notifier(_summary: &str, _body: &str) -> Option<Command> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn arguments(command: &Command) -> Vec<String> {
        command
            .as_std()
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn notify_send_takes_the_texts_after_the_end_of_its_options() {
        let command = command("-Pipeline #7 succeeded", "group/project").unwrap();

        assert_eq!(command.as_std().get_program(), "notify-send");
        assert_eq!(
            arguments(&command),
            [
                "--app-name=glab-tui",
                "--",
                "-Pipeline #7 succeeded",
                "group/project"
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn osascript_reads_the_texts_from_its_arguments() {
        let command = command("Pipeline \"7\" succeeded", "group/project").unwrap();

        assert_eq!(command.as_std().get_program(), "osascript");
        assert_eq!(
            arguments(&command)[6..],
            ["Pipeline \"7\" succeeded", "group/project"]
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn there_is_no_notifier_off_unix() {
        assert!(command("Pipeline #7 succeeded", "group/project").is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hung_notifier_is_killed_after_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("echo $$ > {}; exec sleep 30", pid_file.display());
        let mut notifier = Command::new("sh");
        notifier.args(["-c", &script]);
        let started = std::time::Instant::now();

        run_within(notifier, Duration::from_millis(500)).await;

        assert!(started.elapsed() < Duration::from_secs(10));
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let probe = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!probe.success(), "pid {} is still running", pid.trim());
    }
}
