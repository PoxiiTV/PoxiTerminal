//! `claude-statusline` contra el binario real: sale siempre con 0, imprime el modelo y la cuota,
//! guarda el payload por sesión y no deja a Claude esperando por una statusline encadenada colgada.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pool-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(dir: Option<&PathBuf>, payload: &str) -> (std::process::Output, Duration) {
    let started = Instant::now();
    let mut command = Command::new(env!("CARGO_BIN_EXE_poxiterminal-hook"));
    command.arg("claude-statusline");
    if let Some(dir) = dir {
        command.arg("--dir").arg(dir);
    }
    let mut child =
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
    (child.wait_with_output().unwrap(), started.elapsed())
}

#[test]
fn prints_model_and_quota_and_stores_the_payload_per_session() {
    let dir = scratch("line");
    let payload = r#"{"session_id":"s-42","model":{"display_name":"Opus 5.5"},"rate_limits":{"five_hour":{"used_percentage":21}}}"#;
    let (output, _) = run(Some(&dir), payload);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "\x1b[1mOpus 5.5\x1b[0m \x1b[2m·\x1b[0m \x1b[2m5h\x1b[0m \x1b[32m21%\x1b[0m\n"
    );
    assert_eq!(std::fs::read_to_string(dir.join("statusline").join("s-42.json")).unwrap(), payload);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_a_dir_it_is_a_silent_no_op() {
    let (output, _) = run(None, r#"{"session_id":"x"}"#);
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn a_hung_chained_statusline_cannot_hold_claude_for_long() {
    let dir = scratch("hang");
    std::fs::write(dir.join("chain.txt"), "sleep 30").unwrap();
    let (output, elapsed) = run(Some(&dir), r#"{"session_id":"s-1","model":{"display_name":"Opus 5.5"}}"#);
    assert!(output.status.success());
    assert!(elapsed < Duration::from_secs(8), "tardó {elapsed:?}");
    // Nuestra línea sale aunque la encadenada no responda.
    assert_eq!(String::from_utf8_lossy(&output.stdout), "\x1b[1mOpus 5.5\x1b[0m\n");
    let _ = std::fs::remove_dir_all(&dir);
}
