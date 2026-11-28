use thiserror::Error;

/// First version of the independent WebSocket cloud protocol. This does not
/// change `kinetib_ipc_protocol::IPC_PROTOCOL_VERSION` (currently v4).
pub const CLOUD_PROTOCOL_VERSION: u16 = 1;

/// Select the highest protocol version this server currently implements.
/// A future implementation may add explicit compatibility ranges here.
pub fn negotiate_protocol_version(
    client_minimum: u16,
    client_maximum: u16,
) -> Result<u16, ProtocolNegotiationError> {
    if client_minimum == 0 || client_minimum > client_maximum {
        return Err(ProtocolNegotiationError::InvalidRange);
    }
    if client_minimum <= CLOUD_PROTOCOL_VERSION && client_maximum >= CLOUD_PROTOCOL_VERSION {
        return Ok(CLOUD_PROTOCOL_VERSION);
    }
    Err(ProtocolNegotiationError::NoCommonVersion)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ProtocolNegotiationError {
    #[error("client protocol version range is invalid")]
    InvalidRange,
    #[error("client and server have no common cloud protocol version")]
    NoCommonVersion,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiates_only_an_explicitly_supported_version() {
        assert_eq!(negotiate_protocol_version(1, 1), Ok(1));
        assert_eq!(negotiate_protocol_version(1, 4), Ok(1));
        assert_eq!(
            negotiate_protocol_version(2, 4),
            Err(ProtocolNegotiationError::NoCommonVersion)
        );
        assert_eq!(
            negotiate_protocol_version(0, 1),
            Err(ProtocolNegotiationError::InvalidRange)
        );
    }
}
