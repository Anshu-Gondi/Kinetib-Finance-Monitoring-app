#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZakantoError {
    InvalidArgument,
    BufferTooSmall,
    IoError,
    KeyMismatch,
    NotInitialized,
    UnexpectedStatus(i32),

    // rust only license enum types for license.rs
    InvalidLicense,
    InvalidSignature,
    ExpiredLicense,
}

pub(crate) fn map_status(code: i32) -> Result<(), ZakantoError> {
    match code {
        0 => Ok(()),
        1 => Err(ZakantoError::InvalidArgument),
        2 => Err(ZakantoError::BufferTooSmall),
        3 => Err(ZakantoError::IoError),
        4 => Err(ZakantoError::KeyMismatch),
        other => Err(ZakantoError::UnexpectedStatus(other)),
    }
}
