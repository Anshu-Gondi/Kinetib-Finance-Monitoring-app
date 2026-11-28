use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::{self, Write};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::envelope::{CloudClientEnvelope, CloudServerEnvelope};
use crate::limits::MAX_CLOUD_MESSAGE_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CloudCodecError {
    #[error("cloud message exceeds the configured byte limit")]
    MessageTooLarge,
    #[error("cloud message is not valid protocol JSON")]
    MalformedJson,
    #[error("cloud message could not be serialized")]
    SerializationFailed,
    #[error("cloud message failed contract validation")]
    InvalidEnvelope,
}

pub fn encode_client_envelope(
    envelope: &CloudClientEnvelope,
) -> Result<Zeroizing<Vec<u8>>, CloudCodecError> {
    envelope
        .validate()
        .map_err(|_| CloudCodecError::InvalidEnvelope)?;
    encode_bounded(envelope)
}

pub fn decode_client_envelope(bytes: &[u8]) -> Result<CloudClientEnvelope, CloudCodecError> {
    let envelope: CloudClientEnvelope = decode_bounded(bytes)?;
    envelope
        .validate()
        .map_err(|_| CloudCodecError::InvalidEnvelope)?;
    Ok(envelope)
}

pub fn encode_server_envelope(
    envelope: &CloudServerEnvelope,
) -> Result<Zeroizing<Vec<u8>>, CloudCodecError> {
    envelope
        .validate()
        .map_err(|_| CloudCodecError::InvalidEnvelope)?;
    encode_bounded(envelope)
}

pub fn decode_server_envelope(bytes: &[u8]) -> Result<CloudServerEnvelope, CloudCodecError> {
    let envelope: CloudServerEnvelope = decode_bounded(bytes)?;
    envelope
        .validate()
        .map_err(|_| CloudCodecError::InvalidEnvelope)?;
    Ok(envelope)
}

fn encode_bounded<T: Serialize>(value: &T) -> Result<Zeroizing<Vec<u8>>, CloudCodecError> {
    let mut writer = BoundedWriter::new(MAX_CLOUD_MESSAGE_BYTES)?;
    let result = serde_json::to_writer(&mut writer, value);
    if writer.exceeded_limit() {
        return Err(CloudCodecError::MessageTooLarge);
    }
    if result.is_err() {
        return Err(CloudCodecError::SerializationFailed);
    }
    Ok(writer.into_inner())
}

fn decode_bounded<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, CloudCodecError> {
    if bytes.len() > MAX_CLOUD_MESSAGE_BYTES {
        return Err(CloudCodecError::MessageTooLarge);
    }
    serde_json::from_slice(bytes).map_err(|_| CloudCodecError::MalformedJson)
}

struct BoundedWriter {
    bytes: Zeroizing<Vec<u8>>,
    limit: usize,
    exceeded: bool,
}

impl BoundedWriter {
    fn new(limit: usize) -> Result<Self, CloudCodecError> {
        // Reserve the full bounded message once so a growing Vec never frees
        // an earlier allocation containing serialized financial data.
        let mut bytes = Zeroizing::new(Vec::new());
        bytes
            .try_reserve_exact(limit)
            .map_err(|_| CloudCodecError::SerializationFailed)?;
        Ok(Self {
            bytes,
            limit,
            exceeded: false,
        })
    }

    fn exceeded_limit(&self) -> bool {
        self.exceeded
    }

    fn into_inner(self) -> Zeroizing<Vec<u8>> {
        self.bytes
    }
}

impl Write for BoundedWriter {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        let remaining = self.limit.saturating_sub(self.bytes.len());
        if input.len() > remaining {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "cloud message exceeds configured limit",
            ));
        }
        self.bytes
            .try_reserve(input.len())
            .map_err(|_| io::Error::new(io::ErrorKind::Other, "cloud buffer allocation failed"))?;
        self.bytes.extend_from_slice(input);
        Ok(input.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CloudClientMessage, CloudServerMessage};
    use uuid::Uuid;

    #[test]
    fn client_hello_round_trips_with_stable_envelope_shape() {
        let envelope = CloudClientEnvelope::new(CloudClientMessage::Hello {
            minimum_protocol_version: 1,
            maximum_protocol_version: 3,
            client_build: Some("0.5.2".into()),
        });
        let encoded = encode_client_envelope(&envelope).unwrap();
        let decoded = decode_client_envelope(&encoded).unwrap();
        let encoded_again = encode_client_envelope(&decoded).unwrap();
        assert_eq!(encoded_again.as_slice(), encoded.as_slice());
        assert!(encoded.len() < MAX_CLOUD_MESSAGE_BYTES);
    }

    #[test]
    fn server_message_round_trips_and_keeps_correlation() {
        let correlation = Uuid::new_v4();
        let envelope = CloudServerEnvelope::new(
            CloudServerMessage::HelloAccepted {
                selected_protocol_version: 1,
                server_time_unix: 1_800_000_000,
            },
            Some(correlation),
        );
        let bytes = encode_server_envelope(&envelope).unwrap();
        let decoded = decode_server_envelope(&bytes).unwrap();
        assert_eq!(decoded.correlation_id, Some(correlation));
    }

    #[test]
    fn client_encoder_bounds_the_aggregate_batch_not_only_each_payload() {
        use kinetib_cloud_domain::CloudDeviceId;
        use kinetib_sync_domain::{
            OperationId, OperationKind, RecordId, RecordKey, RecordKind, SyncOperation,
            SyncPayload, MAX_SYNC_PAYLOAD_BYTES,
        };

        let payload = SyncPayload::new(vec![b'x'; MAX_SYNC_PAYLOAD_BYTES]).unwrap();
        let operations = (0..4)
            .map(|_| {
                SyncOperation::new(
                    OperationId::new(),
                    RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
                    CloudDeviceId::new(),
                    OperationKind::Create,
                    None,
                    100,
                    payload.clone(),
                )
                .unwrap()
            })
            .collect();
        let envelope = CloudClientEnvelope::new(CloudClientMessage::PushOperations { operations });
        assert!(matches!(
            encode_client_envelope(&envelope),
            Err(CloudCodecError::MessageTooLarge)
        ));
    }

    #[test]
    fn codec_rejects_oversized_input_before_json_parsing() {
        let bytes = vec![b' '; MAX_CLOUD_MESSAGE_BYTES + 1];
        assert_eq!(
            decode_client_envelope(&bytes),
            Err(CloudCodecError::MessageTooLarge)
        );
    }

    #[test]
    fn codec_rejects_malformed_and_invalid_envelopes() {
        assert_eq!(
            decode_client_envelope(b"not-json"),
            Err(CloudCodecError::MalformedJson)
        );
        // Structurally valid JSON with an invalid protocol message.
        // This must deserialize successfully and fail contract validation.
        let invalid = r#"{"protocol_version":1,"message_id":"00000000-0000-4000-8000-000000000001","message":{"type":"hello","payload":{"minimum_protocol_version":0,"maximum_protocol_version":1,"client_build":null}}}"#;

        assert_eq!(
            decode_client_envelope(invalid.as_bytes()),
            Err(CloudCodecError::InvalidEnvelope)
        );
    }
}
