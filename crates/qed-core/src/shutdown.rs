//! The signals that stop a service: SIGTERM, which Kubernetes sends before it kills a pod after
//! its grace period, and SIGINT from a terminal.

use tokio::signal::unix::{Signal, SignalKind, signal};

/// Listens for SIGTERM and SIGINT from the moment it is made. Make it at start, before anything a
/// signal should drain: until then the default action of SIGTERM ends the process at once.
pub struct Shutdown {
    term: Signal,
    int: Signal,
}

impl Shutdown {
    pub fn listen() -> std::io::Result<Shutdown> {
        Ok(Shutdown {
            term: signal(SignalKind::terminate())?,
            int: signal(SignalKind::interrupt())?,
        })
    }

    /// Resolves at the first SIGTERM or SIGINT and names it.
    pub async fn wait(&mut self) -> &'static str {
        tokio::select! {
            _ = self.term.recv() => "SIGTERM",
            _ = self.int.recv() => "SIGINT",
        }
    }
}

#[cfg(test)]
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
