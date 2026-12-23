use std::io;

use tokio::runtime::{Builder, Runtime};
#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};
#[cfg(windows)]
use tokio::signal::windows::{CtrlBreak, CtrlC, ctrl_break, ctrl_c};

#[cfg(unix)]
type Signals = (Signal, Signal);
#[cfg(windows)]
type Signals = (CtrlC, CtrlBreak);

#[derive(Debug)]
pub struct StopRequests {
    runtime: Runtime,
    signals: Signals,
}

impl StopRequests {
    pub fn listen() -> io::Result<Self> {
        let runtime = Builder::new_current_thread().enable_io().build()?;
        let entered = runtime.enter();
        let signals = register()?;
        drop(entered);
        Ok(Self { runtime, signals })
    }

    pub fn wait(self) {
        let Self { runtime, signals } = self;
        let (mut first, mut second) = signals;
        runtime.block_on(async {
            tokio::select! {
                _ = first.recv() => {}
                _ = second.recv() => {}
            }
        });
    }
}

pub fn wait_for_stop_request() -> io::Result<()> {
    StopRequests::listen()?.wait();
    Ok(())
}

#[cfg(unix)]
fn register() -> io::Result<Signals> {
    Ok((
        signal(SignalKind::interrupt())?,
        signal(SignalKind::terminate())?,
    ))
}

#[cfg(windows)]
fn register() -> io::Result<Signals> {
    Ok((ctrl_c()?, ctrl_break()?))
}
