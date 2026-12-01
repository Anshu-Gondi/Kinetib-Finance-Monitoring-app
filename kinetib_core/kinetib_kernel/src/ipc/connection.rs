//! One persistent local IPC connection, one bounded frame at a time.

use crate::ipc::dispatch::dispatch;
use crate::ipc::framing::{read_payload, write_payload, FrameIoError};
use crate::observability::metrics::Metrics;
use crate::state::KernelState;
use kinetib_ipc_protocol::{
    decode_payload, encode_payload, CodecError, ErrorCode, IpcError, RequestEnvelope,
    ResponseEnvelope, IPC_PROTOCOL_VERSION,
};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::net::UnixStream;
use tokio::time::timeout;
use zeroize::{Zeroize, Zeroizing};

const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub enum ConnectionError {
    #[error("IPC framing failed")]
    Framing(#[from] FrameIoError),
    #[error("IPC payload encoding failed")]
    Encoding(CodecError),
    #[error("IPC connection timed out")]
    Timeout,
}

pub async fn serve_connection(
    mut stream: UnixStream,
    state: Arc<KernelState>,
    metrics: Arc<Metrics>,
) -> Result<(), ConnectionError> {
    loop {
        let payload = timeout(FRAME_READ_TIMEOUT, read_payload(&mut stream))
            .await
            .map_err(|_| ConnectionError::Timeout)??;
        let Some(payload) = payload else {
            return Ok(());
        };
        // Frames can contain passwords, bearer tokens, Google ID tokens and
        // financial payloads. Clear the serialized bytes on every exit path.
        let payload = Zeroizing::new(payload);

        let request: RequestEnvelope = match decode_payload(payload.as_slice()) {
            Ok(request) => request,
            Err(error) => {
                metrics.frame_rejected();
                tracing::warn!(error = ?error, "closing connection after malformed IPC payload");
                return Ok(()); // No trustworthy request_id is available to correlate an error.
            }
        };
        // The request is fully owned after deserialization; release the raw
        // frame buffer before building a potentially large response.
        drop(payload);

        metrics.request_received();
        let mut response = dispatch(&state, request).await;

        let encoded_result = encode_payload(&response);

        tracing::debug!(
            request_id = response.request_id,
            protocol_version = response.protocol_version,
            result_is_ok = response.result.is_ok(),
            encoding_succeeded = encoded_result.is_ok(),
            encoded_bytes = encoded_result
                .as_ref()
                .map(|bytes| bytes.len())
                .unwrap_or(0),
            "KINETIB IPC RESPONSE"
        );
        zeroize_sensitive_response(&mut response);
        let encoded = match encoded_result {
            Ok(encoded) => encoded,
            Err(CodecError::PayloadTooLarge) => {
                // Never attempt to send an oversized response. Fall back to a
                // minimal stable error envelope; this should be rare because
                // the application service already applies a conservative cap.
                let fallback = ResponseEnvelope {
                    protocol_version: IPC_PROTOCOL_VERSION,
                    request_id: response.request_id,
                    result: Err(IpcError {
                        code: ErrorCode::Internal,
                    }),
                };
                encode_payload(&fallback).map_err(ConnectionError::Encoding)?
            }
            Err(error) => return Err(ConnectionError::Encoding(error)),
        };
        let encoded = Zeroizing::new(encoded);
        write_payload(&mut stream, encoded.as_slice()).await?;
        metrics.response_sent();
    }
}

/// Clear secrets and user-provided device labels after response serialization.
/// The serialized frame is separately held in a zeroizing allocation.
fn zeroize_sensitive_response(response: &mut ResponseEnvelope) {
    if let Ok(payload) = &mut response.result {
        match payload {
            kinetib_ipc_protocol::ResponsePayload::Login(login) => {
                login.session_token.zeroize();
            }
            kinetib_ipc_protocol::ResponsePayload::Authenticated(session) => {
                session.session_token.zeroize();
                if let Some(refresh_token) = session.refresh_token.as_mut() {
                    refresh_token.zeroize();
                }
            }
            kinetib_ipc_protocol::ResponsePayload::GoogleAuthChallenge(challenge) => {
                challenge.nonce.zeroize();
            }
            kinetib_ipc_protocol::ResponsePayload::CloudStatus(status) => {
                if let Some(device) = status.device.as_mut() {
                    device.display_name.zeroize();
                }
            }
            _ => {}
        }
    }
}
