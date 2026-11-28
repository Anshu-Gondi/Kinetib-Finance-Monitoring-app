//! Strict transaction payload decoding for CloudSync operation processing.

use super::SyncOperationRepositoryError;
use crate::models::RecurringFrequency;
use kinetib_recurrence::{next_occurrence_at, Frequency};
use kinetib_sync_domain::SyncOperation;
use serde::Deserialize;

const MAX_NAME_BYTES: usize = 128;
const MAX_DESCRIPTION_BYTES: usize = 512;
const MAX_CATEGORY_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[repr(u8)]
#[serde(rename_all = "snake_case")]
pub(super) enum PayloadFrequency {
    Daily = 1,
    Weekly = 2,
    Monthly = 3,
}

/// Full transaction state carried by Create and Update operations.
///
/// Update is a full-state replacement guarded by `expected_revision`, not a
/// partial patch. Server-owned IDs, revision, receipt metadata and account IDs
/// are deliberately excluded from the payload.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TransactionPayload {
    pub(super) name: String,
    pub(super) price: f64,
    pub(super) description: String,
    pub(super) datetime_unix_seconds: i64,
    pub(super) category: String,
    pub(super) is_recurring: bool,
    pub(super) recurring_frequency: Option<PayloadFrequency>,
}

pub(super) fn parse_transaction_payload(operation: &SyncOperation) -> Option<TransactionPayload> {
    let payload: TransactionPayload = serde_json::from_slice(operation.payload.as_bytes()).ok()?;
    if payload.name.trim().is_empty()
        || payload.name.len() > MAX_NAME_BYTES
        || payload.description.len() > MAX_DESCRIPTION_BYTES
        || payload.category.trim().is_empty()
        || payload.category.len() > MAX_CATEGORY_BYTES
        || !payload.price.is_finite()
        || payload.is_recurring != payload.recurring_frequency.is_some()
    {
        return None;
    }

    if let Some(frequency) = payload.recurring_frequency {
        let frequency = to_recurrence_frequency(frequency);
        if next_occurrence_at(
            payload.datetime_unix_seconds,
            payload.datetime_unix_seconds,
            frequency,
        )
        .is_err()
        {
            return None;
        }
    }
    Some(payload)
}

pub(super) fn to_pg_frequency(value: PayloadFrequency) -> RecurringFrequency {
    match value {
        PayloadFrequency::Daily => RecurringFrequency::Daily,
        PayloadFrequency::Weekly => RecurringFrequency::Weekly,
        PayloadFrequency::Monthly => RecurringFrequency::Monthly,
    }
}

fn to_recurrence_frequency(value: PayloadFrequency) -> Frequency {
    match value {
        PayloadFrequency::Daily => Frequency::Daily,
        PayloadFrequency::Weekly => Frequency::Weekly,
        PayloadFrequency::Monthly => Frequency::Monthly,
    }
}

pub(super) fn parse_pg_frequency(
    value: Option<&str>,
) -> Result<Option<PayloadFrequency>, SyncOperationRepositoryError> {
    match value {
        None => Ok(None),
        Some("Daily") | Some("daily") => Ok(Some(PayloadFrequency::Daily)),
        Some("Weekly") | Some("weekly") => Ok(Some(PayloadFrequency::Weekly)),
        Some("Monthly") | Some("monthly") => Ok(Some(PayloadFrequency::Monthly)),
        Some(_) => Err(SyncOperationRepositoryError::InvalidStoredRecord),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinetib_cloud_domain::CloudDeviceId;
    use kinetib_sync_domain::{
        OperationId, OperationKind, RecordId, RecordKey, RecordKind, SyncPayload,
    };

    fn make_create_operation(payload: &[u8]) -> SyncOperation {
        SyncOperation::new(
            OperationId::new(),
            RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
            CloudDeviceId::new(),
            OperationKind::Create,
            None,
            0,
            SyncPayload::new(payload.to_vec()).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn transaction_payload_accepts_the_ipc_create_shape() {
        let operation = make_create_operation(
            br#"{"name":"Groceries","price":42.5,"description":"Weekly shopping","datetime_unix_seconds":1800000000,"category":"food","is_recurring":false,"recurring_frequency":null}"#,
        );
        assert!(parse_transaction_payload(&operation).is_some());
    }

    #[test]
    fn transaction_payload_rejects_unknown_fields() {
        let operation = make_create_operation(
            br#"{"name":"x","price":1.0,"description":"","datetime_unix_seconds":1,"category":"x","is_recurring":false,"recurring_frequency":null,"receipt_url":"https://invalid"}"#,
        );
        assert!(parse_transaction_payload(&operation).is_none());
    }

    #[test]
    fn transaction_payload_rejects_recurring_state_mismatch() {
        let operation = make_create_operation(
            br#"{"name":"x","price":1.0,"description":"","datetime_unix_seconds":1,"category":"x","is_recurring":true,"recurring_frequency":null}"#,
        );
        assert!(parse_transaction_payload(&operation).is_none());
    }

    #[test]
    fn transaction_payload_rejects_overlong_fields_and_non_finite_numbers() {
        let long_name = "x".repeat(MAX_NAME_BYTES + 1);
        let payload = serde_json::json!({
            "name": long_name,
            "price": 1.0,
            "description": "",
            "datetime_unix_seconds": 1,
            "category": "x",
            "is_recurring": false,
            "recurring_frequency": null
        });
        let encoded = serde_json::to_vec(&payload).unwrap();
        assert!(parse_transaction_payload(&make_create_operation(&encoded)).is_none());

        let non_finite = br#"{"name":"x","price":1e999,"description":"","datetime_unix_seconds":1,"category":"x","is_recurring":false,"recurring_frequency":null}"#;
        assert!(parse_transaction_payload(&make_create_operation(non_finite)).is_none());
    }

    #[test]
    fn recurring_frequency_mapping_matches_postgresql_enum_labels() {
        assert!(matches!(
            to_pg_frequency(PayloadFrequency::Daily),
            RecurringFrequency::Daily
        ));
        assert!(matches!(
            to_pg_frequency(PayloadFrequency::Weekly),
            RecurringFrequency::Weekly
        ));
        assert!(matches!(
            to_pg_frequency(PayloadFrequency::Monthly),
            RecurringFrequency::Monthly
        ));
        assert_eq!(
            parse_pg_frequency(Some("Daily")).unwrap(),
            Some(PayloadFrequency::Daily)
        );
        assert_eq!(parse_pg_frequency(None).unwrap(), None);
    }
}
