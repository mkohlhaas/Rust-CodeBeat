use std::path::Path;
use std::process::Command;

#[test]
fn installed_plugins_log_extension_requests_with_plugin_name() {
    let dexed = Path::new("/usr/lib/clap/Dexed.clap");
    if dexed.exists() {
        let output = Command::new(env!("CARGO_BIN_EXE_codebeat"))
            .arg("params")
            .arg(dexed)
            .output()
            .expect("run codebeat params on Dexed");
        assert!(
            output.status.success(),
            "codebeat params failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        for extension in [
            "clap.audio-ports",
            "clap.note-ports",
            "clap.params",
            "clap.state",
            "clap.latency",
            "clap.log",
            "clap.thread-check",
            "clap.timer-support",
            "clap.posix-fd-support",
            "clap.thread-pool",
        ] {
            let expected = format!("[INFO] Dexed: host extension requested: {extension}");
            assert!(
                stderr.contains(&expected),
                "missing log line {expected:?} in:\n{stderr}"
            );
        }
        assert!(
            stderr.contains(
                "[INFO] Dexed: unsupported host extension requested: clap.gui (returning NULL)"
            ),
            "missing unsupported-extension log in:\n{stderr}"
        );
    } else {
        eprintln!("skipping Dexed extension log check: bundle not installed");
    }

    let cardinal = Path::new("/usr/lib/clap/Cardinal.clap");
    if cardinal.exists() {
        let output = Command::new(env!("CARGO_BIN_EXE_codebeat"))
            .arg("params")
            .arg(cardinal)
            .arg("--plugin-id")
            .arg("studio.kx.distrho.cardinal")
            .output()
            .expect("run codebeat params on Cardinal");
        assert!(
            output.status.success(),
            "codebeat params failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("[INFO] Cardinal: host extension requested: clap.params"),
            "missing Cardinal extension log in:\n{stderr}"
        );
    } else {
        eprintln!("skipping Cardinal extension log check: bundle not installed");
    }
}
