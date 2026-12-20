//! `threadrun-trim` shortens output only when it goes straight back to the agent. The test process plays sandboxd,
//! and the outer `sh` the harness, reading its tool's output through `$(…)`.
#![cfg(target_os = "linux")]
use std::process::Command;

#[test]
fn shortens_only_output_that_goes_straight_to_the_agent() {
    let dir = std::env::temp_dir().join(format!("trim-test-{}", std::process::id()));
    let (shims, files) = (dir.join("shims"), dir.join("files"));
    std::fs::create_dir_all(&shims).unwrap();
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("a.txt"), "hello").unwrap();
    let trim = std::env::var("CARGO_BIN_EXE_threadrun-trim").expect("the trim binary");
    std::os::unix::fs::symlink(trim, shims.join("ls")).unwrap();
    // A fixed system path after the shims: inheriting the developer's PATH can pick up another shim for `ls`
    // (for example a toolchain manager's), and the test would then run the wrong binary.
    let path = format!("{}:/usr/local/bin:/usr/bin:/bin", shims.display());
    let harness = |tool: &str| {
        let script = format!("out=$(sh -c '{tool}'); echo \"$out\"");
        let out = Command::new("sh")
            .args(["-c", &script])
            .env("PATH", &path)
            .env("THREADRUN_TRIM", std::process::id().to_string())
            .env("FILES", &files)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let short = |out: &str| !out.contains("total") && out.contains(" 5 a.txt");
    assert!(short(&harness(r#"ls -l "$FILES""#)), "{}", harness(r#"ls -l "$FILES""#));
    assert!(short(&harness(r#"cd "$FILES" && ls -la; true"#)));
    for raw in [
        r#"ls -l "$FILES" | cat"#,
        r#"x=$(ls -l "$FILES"); echo "$x""#,
        r#"ls -l "$FILES" > "$FILES/o"; cat "$FILES/o""#,
    ] {
        assert!(harness(raw).contains("total"), "{raw}: {}", harness(raw));
    }
    assert!(harness(r#"THREADRUN_RAW=1 ls -l "$FILES""#).contains("total"));
    assert!(harness("ls /nonexistent-dir; echo $?").trim().ends_with('2'), "exit codes pass through");
    std::fs::remove_dir_all(&dir).unwrap();
}
