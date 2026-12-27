use std::time::{Duration, Instant};

use crate::Pty;

#[test]
fn dropping_a_pty_with_unread_output_does_not_wait_for_the_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("written");
    let pty = Pty::spawn(
        "/bin/sh",
        &[
            "-c",
            "echo unread; : > \"$0\"; exec sleep 60",
            marker.to_str().unwrap(),
        ],
        &[],
        24,
        80,
        None,
    )
    .unwrap();
    let spawned = Instant::now();
    while !marker.exists() {
        assert!(
            spawned.elapsed() < Duration::from_secs(10),
            "the child never wrote its output"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let dropped = Instant::now();
    drop(pty);
    let elapsed = dropped.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "dropping the PTY took {elapsed:?}"
    );
}
