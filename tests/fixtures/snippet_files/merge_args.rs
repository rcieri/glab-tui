fn merge_args(o: &Opts) -> Args {
    let mut a = args!["merge"];
    if o.squash { a.push("--squash") }
    if o.auto { a.push("--auto") }
    a.push("--sha").push(&o.sha);
    a
}
