//! The signals that stop a service. Kubernetes sends SIGTERM, and a terminal sends Ctrl-C.

#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};
#[cfg(windows)]
use tokio::signal::windows::{CtrlC, ctrl_c};

/// Registers the service's signal listeners before startup work can block.
pub struct Shutdown {
    #[cfg(unix)]
    term: Signal,
    #[cfg(unix)]
    int: Signal,
    #[cfg(windows)]
    int: CtrlC,
}

impl Shutdown {
    pub fn listen() -> std::io::Result<Self> {
        Ok(Self {
            #[cfg(unix)]
            term: signal(SignalKind::terminate())?,
            #[cfg(unix)]
            int: signal(SignalKind::interrupt())?,
            #[cfg(windows)]
            int: ctrl_c()?,
        })
    }

    /// Resolves at the first shutdown signal and names it.
    pub async fn wait(&mut self) -> &'static str {
        #[cfg(unix)]
        tokio::select! {
            _ = self.term.recv() => "SIGTERM",
            _ = self.int.recv() => "SIGINT",
        }
        #[cfg(windows)]
        {
            self.int.recv().await;
            "CTRL_C_EVENT"
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn sigterm_and_sigint_each_end_the_wait() {
        let mut s = Shutdown::listen().unwrap();
        for (number, name) in [(libc::SIGTERM, "SIGTERM"), (libc::SIGINT, "SIGINT")] {
            // SAFETY: kill(2) on this process with a signal the listener above handles; it reads
            // and writes no memory of ours.
            assert_eq!(unsafe { libc::kill(libc::getpid(), number) }, 0);
            let got = tokio::time::timeout(Duration::from_secs(5), s.wait()).await;
            assert_eq!(got.unwrap(), name);
        }
    }
}
