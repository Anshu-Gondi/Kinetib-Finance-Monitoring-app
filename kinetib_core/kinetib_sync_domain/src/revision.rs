use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Monotonically increasing version for one synchronized record. Revision 0
/// is deliberately invalid; newly created cloud records start at revision 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Revision(u64);

impl Revision {
    pub const INITIAL: Self = Self(1);

    pub fn new(value: u64) -> Result<Self, RevisionError> {
        if value == 0 {
            return Err(RevisionError::Zero);
        }
        Ok(Self(value))
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn next(self) -> Result<Self, RevisionError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(RevisionError::Overflow)
    }
}

impl Serialize for Revision {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> Deserialize<'de> for Revision {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = u64::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RevisionError {
    #[error("record revisions start at one")]
    Zero,
    #[error("record revision overflow")]
    Overflow,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisions_are_positive_and_checked() {
        assert_eq!(Revision::INITIAL.get(), 1);
        assert_eq!(Revision::INITIAL.next().unwrap().get(), 2);
        assert_eq!(Revision::new(0), Err(RevisionError::Zero));
        assert_eq!(
            Revision::new(u64::MAX).unwrap().next(),
            Err(RevisionError::Overflow)
        );
    }

    #[test]
    fn deserialization_rejects_zero() {
        assert!(serde_json::from_str::<Revision>("0").is_err());
        assert_eq!(serde_json::from_str::<Revision>("8").unwrap().get(), 8);
    }
}
