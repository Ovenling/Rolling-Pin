use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
};

use rolling_pin_core::EventNotifier;

const MAX_DRAIN_CHUNKS: usize = 16;

/// Coalescing, non-blocking wake source for owner event loops.
#[derive(Debug)]
pub(crate) struct OwnerWake {
    reader: UnixStream,
    notifier: EventNotifier,
}

impl OwnerWake {
    pub(crate) fn new() -> io::Result<Self> {
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        let writer = Arc::new(writer);
        let notifier = EventNotifier::new(move || notify(&writer));
        Ok(Self { reader, notifier })
    }

    pub(crate) fn notifier(&self) -> EventNotifier {
        self.notifier.clone()
    }

    /// Drains every coalesced notification currently visible to the owner.
    pub(crate) fn drain(&self) -> io::Result<()> {
        let mut reader = &self.reader;
        let mut bytes = [0_u8; 256];
        for _ in 0..MAX_DRAIN_CHUNKS {
            match reader.read(&mut bytes) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the owner wake channel closed",
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        // Sustained producers may leave the descriptor readable. The owner
        // will observe it again without sleeping, while this bounded drain
        // preserves dispatch and deadline fairness under request floods.
        Ok(())
    }
}

impl AsFd for OwnerWake {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.reader.as_fd()
    }
}

fn notify(writer: &UnixStream) {
    let mut writer = writer;
    loop {
        match writer.write(&[1]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // A full socket is already readable, so that failure is a
            // coalesced wake. Other write failures cannot be recovered here.
            Ok(_) | Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rustix::{
        event::{PollFd, PollFlags, poll},
        time::Timespec,
    };

    use super::*;

    fn poll_for(wake: &OwnerWake, timeout: Duration) -> usize {
        let timeout = Timespec {
            tv_sec: i64::try_from(timeout.as_secs()).unwrap(),
            tv_nsec: i64::from(timeout.subsec_nanos()),
        };
        let mut descriptors = [PollFd::new(wake, PollFlags::IN)];
        poll(&mut descriptors, Some(&timeout)).unwrap()
    }

    #[test]
    fn notification_wakes_poll_and_drain_returns_it_to_idle() {
        let wake = OwnerWake::new().unwrap();
        wake.notifier().notify();

        assert_eq!(poll_for(&wake, Duration::from_millis(100)), 1);
        wake.drain().unwrap();
        assert_eq!(poll_for(&wake, Duration::ZERO), 0);
    }

    #[test]
    fn repeated_notifications_coalesce_without_leaving_stale_readiness() {
        let wake = OwnerWake::new().unwrap();
        for _ in 0..1_024 {
            wake.notifier().notify();
        }

        assert_eq!(poll_for(&wake, Duration::from_millis(100)), 1);
        wake.drain().unwrap();
        assert_eq!(poll_for(&wake, Duration::ZERO), 0);
    }
}
