//! Tracks the compositor acknowledgement independently from desired policy.
#[derive(Default)]
pub(crate) struct Visibility {
    hidden: bool,
    pending: Option<bool>,
}

impl Visibility {
    pub(crate) fn hidden(&self) -> bool {
        self.hidden
    }

    pub(crate) fn next_request(&self, desired: bool) -> Option<bool> {
        // Keep exactly one acknowledgement in flight. A same-valued old event
        // cannot otherwise be distinguished from a later policy reversal.
        if self.pending.is_some() || self.hidden == desired {
            None
        } else {
            Some(desired)
        }
    }

    pub(crate) fn requested(&mut self, hidden: bool) {
        self.pending = Some(hidden);
    }

    pub(crate) fn acknowledge(&mut self, hidden: bool) -> bool {
        if self.pending == Some(hidden) {
            self.hidden = hidden;
            self.pending = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_show_finishes_before_a_new_capture_hide() {
        let mut visibility = Visibility::default();
        visibility.requested(true);
        assert!(visibility.acknowledge(true));
        assert_eq!(visibility.next_request(false), Some(false));
        visibility.requested(false);
        // A new hold wants hidden pins, but must first drain the older Show ack.
        assert_eq!(visibility.next_request(true), None);
        assert!(!visibility.acknowledge(true));
        assert_eq!(visibility.next_request(true), None);
        assert!(visibility.acknowledge(false));
        assert_eq!(visibility.next_request(true), Some(true));
        visibility.requested(true);
        assert!(!visibility.acknowledge(false));
        assert!(visibility.acknowledge(true));
        assert!(visibility.hidden());
        assert_eq!(visibility.next_request(true), None);
    }

    #[test]
    fn stale_acknowledgements_cannot_change_confirmed_visibility() {
        let mut visibility = Visibility::default();
        visibility.requested(true);
        assert!(visibility.acknowledge(true));
        assert!(!visibility.acknowledge(false));
        assert!(visibility.hidden());
        assert_eq!(visibility.next_request(true), None);
    }

    #[test]
    fn an_abandoned_hide_finishes_before_restoration_is_issued() {
        let mut visibility = Visibility::default();
        assert_eq!(visibility.next_request(true), Some(true));
        visibility.requested(true);
        assert_eq!(visibility.next_request(false), None);
        assert!(visibility.acknowledge(true));
        assert_eq!(visibility.next_request(false), Some(false));
        visibility.requested(false);
        assert!(visibility.acknowledge(false));
        assert!(!visibility.hidden());
        assert_eq!(visibility.next_request(false), None);
    }
}
