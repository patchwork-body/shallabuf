use tracing_appender::non_blocking::WorkerGuard;

use crate::{install_panic_hook, setup_logging};

/// Sets up logging and installs the panic hook.
///
/// Keep the returned guard alive until the process exits:
/// dropping it stops the log writer,
/// so `let _ = init()?` loses every log line after it.
///
/// # Errors
///
/// Returns an error if:
/// - logging setup fails (see [`setup_logging`]);
pub fn init() -> anyhow::Result<WorkerGuard> {
    let guard = setup_logging()?;
    install_panic_hook();

    Ok(guard)
}
