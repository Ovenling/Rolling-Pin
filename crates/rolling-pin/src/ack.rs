use crate::pins::PinSurfaceEvent;
use rolling_pin_core::PinId;

#[derive(Debug, Clone, Copy)]
pub enum Ack {
    Add(PinId),
    Remove(PinId),
    Visibility(bool),
    Config,
}
impl Ack {
    pub fn matches(self, event: &PinSurfaceEvent) -> bool {
        match (self, event) {
            (Self::Add(id), PinSurfaceEvent::Added { pin_id })
            | (Self::Remove(id), PinSurfaceEvent::Removed { pin_id }) => id == *pin_id,
            (Self::Visibility(target), PinSurfaceEvent::VisibilityChanged { hidden }) => {
                target == *hidden
            }
            (Self::Config, PinSurfaceEvent::ConfigurationUpdated) => true,
            _ => false,
        }
    }
    pub fn failure(self, event: &PinSurfaceEvent) -> Option<String> {
        let PinSurfaceEvent::CommandFailed {
            pin_id,
            operation,
            reason,
        } = event
        else {
            return None;
        };
        let relevant = match self {
            Self::Add(id) => *pin_id == Some(id) && *operation == "add",
            Self::Remove(id) => *pin_id == Some(id) && *operation == "remove",
            Self::Config => pin_id.is_none() && *operation == "update config",
            Self::Visibility(_) => false,
        };
        relevant.then(|| reason.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unrelated_pin_failures_cannot_fail_another_operation() {
        let first = PinId::new();
        let second = PinId::new();
        let failure = PinSurfaceEvent::CommandFailed {
            pin_id: Some(first),
            operation: "remove",
            reason: "already removed".into(),
        };
        assert!(Ack::Config.failure(&failure).is_none());
        assert!(Ack::Add(second).failure(&failure).is_none());
        assert!(Ack::Remove(first).failure(&failure).is_some());
        assert!(Ack::Config.matches(&PinSurfaceEvent::ConfigurationUpdated));
        assert!(!Ack::Add(first).matches(&PinSurfaceEvent::Added { pin_id: second }));
    }
}
