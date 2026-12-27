//! Lets a running program end cleanly on SIGINT and SIGTERM.

#[cfg(unix)]
mod unix {
    use std::io;
    use std::sync::atomic::{AtomicI32, Ordering};

    use crate::internal::ui::tea::Msg;

    static RECEIVED: AtomicI32 = AtomicI32::new(0);

    extern "C" fn remember(signal: libc::c_int) {
        RECEIVED.store(signal, Ordering::Relaxed);
    }

    /// Catches the signals until it is dropped. Then the earlier handling is
    /// back, so that ctrl+c ends the launcher again.
    pub struct Signals {
        earlier: Vec<(libc::c_int, libc::sigaction)>,
    }

    impl Signals {
        pub fn catch() -> io::Result<Self> {
            RECEIVED.store(0, Ordering::Relaxed);
            let mut signals = Signals {
                earlier: Vec::new(),
            };
            for signal in [libc::SIGINT, libc::SIGTERM] {
                // SAFETY: the zeroed structures are valid values of the C type
                // and are filled in before use. The handler only stores to an
                // atomic, which is safe inside a signal handler.
                let earlier = unsafe {
                    let mut action: libc::sigaction = std::mem::zeroed();
                    let mut earlier: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = remember as *const () as libc::sighandler_t;
                    action.sa_flags = libc::SA_RESTART;
                    if libc::sigaction(signal, &action, &mut earlier) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    earlier
                };
                signals.earlier.push((signal, earlier));
            }
            Ok(signals)
        }

        pub fn message(&self) -> Option<Msg> {
            match RECEIVED.swap(0, Ordering::Relaxed) {
                0 => None,
                libc::SIGINT => Some(Msg::Interrupt),
                _ => Some(Msg::Quit),
            }
        }
    }

    impl Drop for Signals {
        fn drop(&mut self) {
            for (signal, earlier) in &self.earlier {
                // SAFETY: `earlier` came from sigaction for the same signal.
                unsafe {
                    libc::sigaction(*signal, earlier, std::ptr::null_mut());
                }
            }
        }
    }
}

#[cfg(unix)]
pub use unix::Signals;

/// The Windows console reports ctrl+c as a key.
#[cfg(not(unix))]
pub struct Signals;

#[cfg(not(unix))]
impl Signals {
    pub fn catch() -> std::io::Result<Self> {
        Ok(Signals)
    }

    pub fn message(&self) -> Option<super::Msg> {
        None
    }
}
