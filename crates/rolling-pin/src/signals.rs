use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
};

use async_signal::{Signal, Signals};
use futures_core::Stream;
use rolling_pin_core::EventNotifier;

const HANDLED_SIGNALS: [Signal; 3] = [Signal::Hup, Signal::Int, Signal::Term];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaemonIntent {
    Reload,
    Shutdown,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PendingIntents {
    reload: bool,
    shutdown: bool,
}

impl PendingIntents {
    fn observe(&mut self, signal: Signal) {
        match signal {
            Signal::Hup => self.reload = true,
            Signal::Int | Signal::Term => self.shutdown = true,
            _ => {}
        }
    }

    const fn resolve(self) -> Option<DaemonIntent> {
        if self.shutdown {
            Some(DaemonIntent::Shutdown)
        } else if self.reload {
            Some(DaemonIntent::Reload)
        } else {
            None
        }
    }
}

/// Safe signal-to-owner-loop bridge.
///
/// `async-signal` performs only a bounded socket notification from its signal
/// handler. The daemon polls that socket from the owning thread, so config and
/// Wayland state are never touched from signal context.
#[derive(Debug)]
pub(crate) struct SignalMonitor {
    signals: Signals,
    owner_waker: Arc<SignalOwnerWaker>,
}

impl SignalMonitor {
    pub(crate) fn new(owner_wake: EventNotifier) -> io::Result<Self> {
        Signals::new(HANDLED_SIGNALS).map(|signals| Self {
            signals,
            owner_waker: Arc::new(SignalOwnerWaker(owner_wake)),
        })
    }

    /// Drains every currently pending notification without blocking.
    /// Shutdown wins when a reload and termination signal arrive together;
    /// repeated HUP notifications coalesce into one owner-loop reload.
    pub(crate) fn poll_intent(&mut self) -> io::Result<Option<DaemonIntent>> {
        let waker = Waker::from(Arc::clone(&self.owner_waker));
        let mut context = Context::from_waker(&waker);
        let mut pending = PendingIntents::default();

        loop {
            match Pin::new(&mut self.signals).poll_next(&mut context) {
                Poll::Ready(Some(Ok(signal))) => pending.observe(signal),
                Poll::Ready(Some(Err(error))) => return Err(error),
                Poll::Ready(None) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the Unix signal notification stream stopped",
                    ));
                }
                Poll::Pending => return Ok(pending.resolve()),
            }
        }
    }
}

#[derive(Debug)]
struct SignalOwnerWaker(EventNotifier);

impl Wake for SignalOwnerWaker {
    fn wake(self: Arc<Self>) {
        self.0.notify();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn hup_requests_reload() {
        let mut pending = PendingIntents::default();
        pending.observe(Signal::Hup);

        assert_eq!(pending.resolve(), Some(DaemonIntent::Reload));
    }

    #[test]
    fn interrupt_and_terminate_request_shutdown() {
        for signal in [Signal::Int, Signal::Term] {
            let mut pending = PendingIntents::default();
            pending.observe(signal);

            assert_eq!(pending.resolve(), Some(DaemonIntent::Shutdown));
        }
    }

    #[test]
    fn shutdown_takes_precedence_over_a_queued_reload() {
        let mut pending = PendingIntents::default();
        pending.observe(Signal::Hup);
        pending.observe(Signal::Term);

        assert_eq!(pending.resolve(), Some(DaemonIntent::Shutdown));
    }

    #[test]
    fn repeated_reload_requests_are_coalesced() {
        let mut pending = PendingIntents::default();
        pending.observe(Signal::Hup);
        pending.observe(Signal::Hup);

        assert_eq!(pending.resolve(), Some(DaemonIntent::Reload));
    }

    #[test]
    fn unrelated_signals_do_not_create_an_intent() {
        let mut pending = PendingIntents::default();
        pending.observe(Signal::Usr1);

        assert_eq!(pending.resolve(), None);
    }

    #[test]
    fn stream_waker_notifies_the_owner_without_signal_context_work() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let waker = Arc::new(SignalOwnerWaker(EventNotifier::new(move || {
            observed.fetch_add(1, Ordering::Relaxed);
        })));

        Wake::wake_by_ref(&waker);

        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}
