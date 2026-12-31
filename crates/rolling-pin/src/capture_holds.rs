//! Socket-owned capture exclusion. An idle client needs no periodic owner wakeup.
use crate::protocol::{Response, write_frame};
use serde_json::json;
use std::{
    io::{self, Read},
    os::unix::net::UnixStream,
};

const MAX_HOLDS: usize = 16;

struct Hold {
    socket: UnixStream,
    acknowledged: bool,
}

#[derive(Default)]
pub(crate) struct CaptureHolds {
    holds: Vec<Hold>,
}

impl CaptureHolds {
    pub(crate) fn is_empty(&self) -> bool {
        self.holds.is_empty()
    }

    pub(crate) fn sockets(&self) -> impl Iterator<Item = &UnixStream> {
        self.holds.iter().map(|hold| &hold.socket)
    }

    pub(crate) fn insert(&mut self, socket: UnixStream) -> Result<(), String> {
        if self.holds.len() >= MAX_HOLDS {
            return Err("maximum capture hold count reached".into());
        }
        socket
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        self.holds.push(Hold {
            socket,
            acknowledged: false,
        });
        Ok(())
    }

    pub(crate) fn rollback_last(&mut self) {
        self.holds.pop();
    }

    /// Called only after confirmed compositor unmapping. Failed replies release
    /// their sockets immediately, including clients that died before the ack.
    pub(crate) fn acknowledge_hidden(&mut self) -> bool {
        let before = self.holds.len();
        self.holds.retain_mut(|hold| {
            if hold.acknowledged {
                return true;
            }
            let response = Response::from_result(Ok(json!({"hidden":true})));
            hold.acknowledged = write_frame(&mut hold.socket, &response).is_ok();
            hold.acknowledged
        });
        before != self.holds.len()
    }

    /// Poll indices belong to the current socket list. EOF, errors, or an
    /// unexpected second request end the hold; readiness races retain it.
    pub(crate) fn release_ready(&mut self, ready: &[usize]) -> bool {
        let before = self.holds.len();
        let mut index = 0;
        self.holds.retain_mut(|hold| {
            let check = ready.contains(&index);
            index += 1;
            if !check {
                return true;
            }
            let mut byte = [0];
            matches!(hold.socket.read(&mut byte), Err(error)
                if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted))
        });
        before != self.holds.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::read_frame;
    use rustix::event::{PollFd, PollFlags, poll};
    use std::io::Write;

    #[test]
    fn acknowledgement_retains_the_socket_until_peer_disconnect() {
        let (server, mut client) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let mut holds = CaptureHolds::default();
        holds.insert(server).unwrap();
        let mut byte = [0];
        assert_eq!(
            client.read(&mut byte).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!holds.acknowledge_hidden());
        client.set_nonblocking(false).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        let response: Response = serde_json::from_slice(&read_frame(&mut client).unwrap()).unwrap();
        assert!(response.ok);
        assert_eq!(response.result, json!({"hidden":true}));
        drop(client);
        let mut fds: Vec<_> = holds
            .sockets()
            .map(|socket| PollFd::new(socket, PollFlags::IN))
            .collect();
        assert_eq!(poll(&mut fds, None).unwrap(), 1);
        assert!(!fds[0].revents().is_empty());
        drop(fds);
        assert!(holds.release_ready(&[0]));
        assert!(holds.is_empty());
    }

    #[test]
    fn failed_acknowledgement_releases_an_abandoned_hold() {
        let (server, client) = UnixStream::pair().unwrap();
        let mut holds = CaptureHolds::default();
        holds.insert(server).unwrap();
        drop(client);
        assert!(holds.acknowledge_hidden());
        assert!(holds.is_empty());
    }

    #[test]
    fn capacity_is_recovered_when_a_peer_disconnects() {
        let mut holds = CaptureHolds::default();
        let mut clients = Vec::new();
        for _ in 0..16 {
            let (server, client) = UnixStream::pair().unwrap();
            holds.insert(server).unwrap();
            clients.push(client);
        }
        let (overflow, _) = UnixStream::pair().unwrap();
        assert!(holds.insert(overflow).is_err());
        clients.remove(0);
        assert!(holds.release_ready(&[0]));
        let (server, _client) = UnixStream::pair().unwrap();
        assert!(holds.insert(server).is_ok());
    }

    #[test]
    fn extra_protocol_data_releases_only_the_ready_hold() {
        let mut holds = CaptureHolds::default();
        let (first, mut client) = UnixStream::pair().unwrap();
        let (second, _other) = UnixStream::pair().unwrap();
        holds.insert(first).unwrap();
        holds.insert(second).unwrap();
        assert!(!holds.release_ready(&[0]));
        client.write_all(b"unexpected").unwrap();
        assert!(holds.release_ready(&[0]));
        assert_eq!(holds.sockets().count(), 1);
    }
}
