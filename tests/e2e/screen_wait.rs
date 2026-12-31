use std::time::{Duration, Instant};

const FRAME_QUIET: Duration = Duration::from_millis(200);

/// What `TestSession::wait_for_screen_without` has seen so far.
pub struct ScreenWait<'a> {
    gone: &'a str,
    start: Instant,
    last_drawn: Instant,
    /// How long no cell had been drawn at the last check.
    quiet: Duration,
    left_at: Option<Duration>,
}

impl<'a> ScreenWait<'a> {
    pub fn new(gone: &'a str, start: Instant) -> Self {
        Self {
            gone,
            start,
            last_drawn: start,
            quiet: Duration::ZERO,
            left_at: None,
        }
    }

    /// Takes in one read of the output: whether it `drew` a cell, and the
    /// `screen` after it. Returns whether the text is gone and no cell has
    /// been drawn for `FRAME_QUIET`.
    pub fn check(&mut self, now: Instant, drew: bool, screen: &str) -> bool {
        if drew {
            self.last_drawn = now;
        }
        self.quiet = now - self.last_drawn;
        if screen.contains(self.gone) {
            self.left_at = None;
            return false;
        }
        self.left_at.get_or_insert(now - self.start);
        self.quiet >= FRAME_QUIET
    }

    pub fn timeout_message(&self, now: Instant, screen: &str) -> String {
        let gone = self.gone;
        let left = match self.left_at {
            Some(at) => format!("left after {} ms", at.as_millis()),
            None => "was still on the screen".to_string(),
        };
        format!(
            "Timeout after {} ms waiting for '{gone}' to leave the screen and the output to settle: \
             '{gone}' {left}, last drawn output {} ms before the last check ({} ms of quiet needed). \
             Current screen:\n{screen}",
            (now - self.start).as_millis(),
            self.quiet.as_millis(),
            FRAME_QUIET.as_millis(),
        )
    }
}

mod tests {
    use super::*;
    use crate::TerminalEmulator;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn timeout_says_the_text_stayed_and_since_when_the_output_was_quiet() {
        let start = Instant::now();
        let mut wait = ScreenWait::new("notice", start);

        assert!(!wait.check(start + ms(100), true, "notice"));
        assert!(!wait.check(start + ms(590), false, "notice"));

        let message = wait.timeout_message(start + ms(600), "notice");
        assert!(message.starts_with("Timeout after 600 ms"), "{message}");
        assert!(
            message.contains(
                "'notice' was still on the screen, last drawn output 490 ms before the last check"
            ),
            "{message}"
        );
    }

    #[test]
    fn timeout_says_when_the_text_left_and_that_the_output_never_settled() {
        let start = Instant::now();
        let mut wait = ScreenWait::new("notice", start);

        assert!(!wait.check(start + ms(100), true, "notice"));
        assert!(!wait.check(start + ms(1000), true, "x"));
        assert!(!wait.check(start + ms(1150), true, "x"));
        assert!(!wait.check(start + ms(1349), false, "x"));

        let message = wait.timeout_message(start + ms(1360), "x");
        assert!(
            message.contains(
                "'notice' left after 1000 ms, last drawn output 199 ms before the last check"
            ),
            "{message}"
        );
    }

    /// ratatui ends every draw with a style reset and the cursor's visibility,
    /// even when no cell changed, and glab-tui draws on every tick.
    #[test]
    fn a_redraw_that_draws_no_cell_does_not_break_the_quiet() {
        let start = Instant::now();
        let mut wait = ScreenWait::new("notice", start);
        let mut emulator = TerminalEmulator::new(24, 80);
        let mut check = |at, output: &[u8]| {
            let drew = emulator.write_bytes(output);
            wait.check(start + ms(at), drew, &emulator.get_text())
        };

        let redraw = b"\x1b[39m\x1b[49m\x1b[59m\x1b[0m\x1b[?25l";

        assert!(!check(0, b"notice"));
        assert!(!check(100, b"\x1b[1;1H      "));
        assert!(!check(250, redraw));
        assert!(!check(290, b"\x1b[2J"));
        assert!(!check(450, redraw));
        assert!(check(490, redraw));
    }
}
