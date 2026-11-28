//! Cloud Sync v5 client methods, kept separate from the core IPC request path.

use super::{zeroize_payload, IpcClient};
use crate::error::ClientError;
use crate::transport::PayloadTransport;
use kinetib_ipc_protocol::dto::cloud_sync::{valid_conflict_resolution, valid_ipc_sync_operations};
use kinetib_ipc_protocol::{
    ChangeCursor, CloudStatusResponse, Command, ConflictId, ConflictResolution, ErrorCode,
    FeedbackStatusResponse, LocalOnlyTransitionResponse, OperationFingerprint, OperationId,
    RegisterCloudDeviceRequest, RegisterCloudDeviceResponse, ResponsePayload, StorageMode,
    SyncChangePage, SyncConflictResolutionResponse, SyncCursorAcknowledgement, SyncOperation,
    SyncOperationStatusResponse, SyncOperationsResponse, SynchronizationReadyResponse,
};
use std::collections::HashMap;
use uuid::Uuid;

impl<T: PayloadTransport> IpcClient<T> {
    /// Read the server-confirmed cloud device and synchronization checkpoint state.
    pub async fn get_cloud_status(&mut self) -> Result<CloudStatusResponse, ClientError> {
        let token = self.current_cloud_token()?;
        let response = self.round_trip(Command::GetCloudStatus, Some(token)).await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::CloudStatus(status) if status.is_well_formed() => {
                self.registered_device_id = status.device.as_ref().map(|device| device.device_id);
                Ok(status)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Register a stable installation ID. Persist `registration.device_id`
    /// locally before calling and reuse it for subsequent registrations/retries.
    pub async fn register_cloud_device(
        &mut self,
        registration: RegisterCloudDeviceRequest,
    ) -> Result<RegisterCloudDeviceResponse, ClientError> {
        let expected_device_id = registration.device_id;
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(Command::RegisterCloudDevice { registration }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::CloudDeviceRegistered(device)
                if device.is_well_formed() && device.device_id == expected_device_id =>
            {
                self.registered_device_id = Some(device.device_id);
                Ok(device)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Retrieve status for a feedback submission owned by this cloud account.
    pub async fn get_feedback_status(
        &mut self,
        submission_id: Uuid,
    ) -> Result<FeedbackStatusResponse, ClientError> {
        if submission_id.is_nil() {
            return Err(ClientError::InvalidRequest);
        }
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(Command::GetFeedbackStatus { submission_id }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::FeedbackStatus(status)
                if status.is_well_formed() && status.submission_id == submission_id =>
            {
                Ok(status)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Begin/resume sync from the replica's durable local cursor.
    pub async fn begin_synchronization(
        &mut self,
        after_cursor: ChangeCursor,
    ) -> Result<SynchronizationReadyResponse, ClientError> {
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(Command::BeginSynchronization { after_cursor }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::SynchronizationReady(result)
                if result.is_well_formed() && result.requested_after_cursor == after_cursor =>
            {
                Ok(result)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Push durable operations. The same operation IDs and immutable payloads
    /// must be reused after an uncertain transport outcome.
    pub async fn push_sync_operations(
        &mut self,
        operations: Vec<SyncOperation>,
    ) -> Result<SyncOperationsResponse, ClientError> {
        // Validate the caller-owned Vec before allocating the expected-result map.
        // The protocol helper bounds both operation count and each payload size.
        if !valid_ipc_sync_operations(&operations) {
            return Err(ClientError::InvalidRequest);
        }
        let expected: HashMap<OperationId, OperationFingerprint> = operations
            .iter()
            .map(|operation| (operation.operation_id, operation.request_fingerprint()))
            .collect();
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(Command::PushSyncOperations { operations }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::SyncOperationsProcessed(results)
                if results.validate()
                    && results.results.len() == expected.len()
                    && results.results.iter().all(|result| {
                        expected.get(&result.operation_id) == Some(&result.request_fingerprint)
                    }) =>
            {
                Ok(results)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Pull at most the IPC v5 bounded number of changes after a committed cursor.
    pub async fn pull_sync_changes(
        &mut self,
        after_cursor: ChangeCursor,
        limit: u16,
    ) -> Result<SyncChangePage, ClientError> {
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(
                Command::PullSyncChanges {
                    after_cursor,
                    limit,
                },
                Some(token),
            )
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::SyncChanges(page)
                if page.validate() && page.after_cursor == after_cursor =>
            {
                Ok(page)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Acknowledge only after the matching change page has committed locally.
    pub async fn acknowledge_sync_cursor(
        &mut self,
        applied_through: ChangeCursor,
    ) -> Result<SyncCursorAcknowledgement, ClientError> {
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(
                Command::AcknowledgeSyncCursor { applied_through },
                Some(token),
            )
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::SyncCursorAcknowledged(result)
                if result.acknowledged_cursor == applied_through =>
            {
                Ok(result)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Resolve an uncertain push result with the original durable operation ID.
    pub async fn get_sync_operation_result(
        &mut self,
        operation_id: OperationId,
    ) -> Result<SyncOperationStatusResponse, ClientError> {
        if operation_id.is_nil() {
            return Err(ClientError::InvalidRequest);
        }
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(
                Command::GetSyncOperationResult { operation_id },
                Some(token),
            )
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::SyncOperationStatus(status)
                if status.is_well_formed()
                    && status
                        .result
                        .as_ref()
                        .is_none_or(|result| result.operation_id == operation_id) =>
            {
                Ok(status)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Resolve a conflict. ReapplyLocal is checked by the shared domain and must
    /// carry a new operation ID against the cloud's current revision.
    pub async fn resolve_sync_conflict(
        &mut self,
        conflict_id: ConflictId,
        resolution: ConflictResolution,
    ) -> Result<SyncConflictResolutionResponse, ClientError> {
        if !valid_conflict_resolution(conflict_id, &resolution) {
            return Err(ClientError::InvalidRequest);
        }
        let expected_replacement = match &resolution {
            ConflictResolution::AcceptCloud => None,
            ConflictResolution::ReapplyLocal(operation) => {
                Some((operation.operation_id, operation.request_fingerprint()))
            }
        };
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(
                Command::ResolveSyncConflict {
                    conflict_id,
                    resolution,
                },
                Some(token),
            )
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::SyncConflictResolved(result)
                if result.is_well_formed()
                    && result.conflict_id == conflict_id
                    && result.replacement_result.as_ref().map(|replacement| {
                        (replacement.operation_id, replacement.request_fingerprint)
                    }) == expected_replacement =>
            {
                Ok(result)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Switch this installation to LocalOnly. Cloud account/data remain intact;
    /// the local bearer token is erased after a confirmed transition. If the
    /// transport outcome is uncertain, clear the token as a safety measure.
    pub async fn switch_to_local_only(
        &mut self,
    ) -> Result<LocalOnlyTransitionResponse, ClientError> {
        let token = self.current_cloud_token()?;
        let response = self
            .round_trip(Command::SwitchToLocalOnly, Some(token))
            .await;
        match response {
            Ok(ResponsePayload::LocalOnlyTransitioned(result)) if result.is_well_formed() => {
                self.clear_local_session();
                Ok(result)
            }
            Ok(mut other) => {
                zeroize_payload(&mut other);
                self.clear_local_session();
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
            Err(error) => {
                if matches!(
                    error,
                    ClientError::RequestTimeout
                        | ClientError::Transport
                        | ClientError::InvalidFrame
                        | ClientError::MalformedResponse
                        | ClientError::RequestIdMismatch
                        | ClientError::IncompatibleProtocolVersion
                        | ClientError::Remote(ErrorCode::Unauthenticated)
                ) {
                    self.clear_local_session();
                }
                Err(error)
            }
        }
    }

    fn current_cloud_token(&self) -> Result<String, ClientError> {
        if !matches!(
            self.session_metadata,
            Some(metadata) if metadata.storage_mode == StorageMode::CloudSync
        ) {
            return Err(ClientError::Remote(ErrorCode::Forbidden));
        }
        self.current_token()
    }
}
