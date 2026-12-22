use std::io;

use tokio::runtime::Builder;

pub fn wait_for_stop_request() -> io::Result<()> {
    Builder::new_current_thread()
        .enable_io()
        .build()?
        .block_on(stop_requested())
}

#[cfg(unix)]
async fn stop_requested() -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    Ok(())
}

#[cfg(windows)]
async fn stop_requested() -> io::Result<()> {
    use tokio::signal::windows::{ctrl_break, ctrl_c};

    let mut interrupt = ctrl_c()?;
    let mut break_key = ctrl_break()?;
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = break_key.recv() => {}
    }
    Ok(())
}
