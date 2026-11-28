use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Opaque, server-assigned position in the ordered cloud change journal.
/// Zero means "before the first change" and is a valid initial checkpoint.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct ChangeCursor(u64);

impl ChangeCursor {
    pub const START: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn is_after(self, other: Self) -> bool {
        self.0 > other.0
    }

    pub fn checked_next(self) -> Result<Self, CursorError> {
        self.0.checked_add(1).map(Self).ok_or(CursorError::Overflow)
    }

    /// Checkpoint acknowledgement is monotonic and may not exceed the last
    /// cursor actually delivered to and committed by the local replica.
    pub fn validate_acknowledgement(
        current_acknowledged: Self,
        requested: Self,
        delivered_through: Self,
    ) -> Result<Self, CursorError> {
        if requested < current_acknowledged {
            return Err(CursorError::Regression);
        }
        if requested > delivered_through {
            return Err(CursorError::BeyondDelivered);
        }
        Ok(requested)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CursorError {
    #[error("change cursor overflow")]
    Overflow,
    #[error("acknowledged cursor cannot move backwards")]
    Regression,
    #[error("cannot acknowledge changes that were not delivered")]
    BeyondDelivered,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_acknowledgement_cannot_regress_or_skip_undelivered_changes() {
        let acknowledged = ChangeCursor::new(10);
        assert_eq!(
            ChangeCursor::validate_acknowledgement(
                acknowledged,
                ChangeCursor::new(9),
                acknowledged,
            ),
            Err(CursorError::Regression)
        );
        assert_eq!(
            ChangeCursor::validate_acknowledgement(
                acknowledged,
                ChangeCursor::new(12),
                ChangeCursor::new(11),
            ),
            Err(CursorError::BeyondDelivered)
        );
        assert_eq!(
            ChangeCursor::validate_acknowledgement(
                acknowledged,
                ChangeCursor::new(11),
                ChangeCursor::new(11),
            ),
            Ok(ChangeCursor::new(11))
        );
    }
}
