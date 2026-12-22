//! Phase 0 verification: the Secret Service backend must be *persistent*.
//!
//! A same-process round-trip cannot distinguish a real store from keyring's
//! in-memory mock, so the sentinel is written here and read back by the app
//! binary in a separate process. The mock store would fail that read.

use std::process::Command;

const SERVICE: &str = "qwen-cloud-dm";

fn probe(op: &str, account: &str, value: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qdm"));
    cmd.args(["__keyring_probe", op, SERVICE, account]);
    if let Some(v) = value {
        cmd.arg(v);
    }
    cmd.output().expect("spawn keyring probe")
}

#[test]
fn secret_service_is_persistent_across_processes() {
    let account = "__persistence_test__";
    let sentinel = format!("persist-{}", std::process::id());

    let entry = keyring::Entry::new(SERVICE, account).expect("entry");
    entry.set_password(&sentinel).expect("write sentinel (Secret Service available?)");

    let out = probe("read", account, None);
    assert!(
        out.status.success(),
        "cross-process read failed — store is mocked or unavailable: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), sentinel);

    let out = probe("delete", account, None);
    assert!(out.status.success(), "cross-process delete failed");
    assert!(entry.get_password().is_err(), "sentinel must be gone after delete");
}

#[test]
fn startup_self_test_passes() {
    qdm_cloud::credentials::startup_self_test().expect("startup self-test");
}
