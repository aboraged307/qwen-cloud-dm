//! Binary entry point. The hidden `__keyring_probe` subcommand exists so the
//! persistence integration test can read a sentinel from a *separate
//! process*, proving the store is not the in-memory mock.

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("__keyring_probe") {
        std::process::exit(keyring_probe(&args[2..]));
    }

    let _guard = match qdm_app::startup() {
        Ok(guard) => guard,
        Err(err) => {
            tracing::error!(error = %err, "startup failed");
            std::process::exit(1);
        }
    };
    tracing::info!("startup checks passed; launching UI");

    use qdm_ui::UiRenderer;
    let state = qdm_ui::AppState::new(qdm_ui::detect_locale());
    if let Err(err) = Box::new(qdm_ui::EguiRenderer).run(state) {
        tracing::error!(error = %err, "UI exited with error");
        std::process::exit(1);
    }
}

/// Test-harness IPC over stdout/stderr (data output, not production logging).
fn keyring_probe(args: &[String]) -> i32 {
    let (Some(op), Some(service), Some(account)) = (args.first(), args.get(1), args.get(2)) else {
        eprintln!("usage: __keyring_probe <write|read|delete> <service> <account> [value]");
        return 2;
    };
    let entry = match keyring::Entry::new(service, account) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("entry error: {e}");
            return 1;
        }
    };
    let result = match op.as_str() {
        "write" => match args.get(3) {
            Some(value) => entry.set_password(value),
            None => {
                eprintln!("write requires a value");
                return 2;
            }
        },
        "read" => match entry.get_password() {
            Ok(value) => {
                println!("{value}");
                return 0;
            }
            Err(e) => Err(e),
        },
        "delete" => entry.delete_credential(),
        other => {
            eprintln!("unknown op {other}");
            return 2;
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("keyring error: {e}");
            1
        }
    }
}
