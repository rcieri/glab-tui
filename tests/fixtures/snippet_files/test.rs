#[test]
fn squash_adds_the_squash_flag() {
    assert!(merge_args(&Opts::squash()).contains("--squash"));
}
