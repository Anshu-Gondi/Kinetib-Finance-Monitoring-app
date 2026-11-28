//! Fixed-provider OIDC verification and one-time login challenges.

mod google;
mod nonce;

pub use google::{GoogleIdentity, GoogleOidcError, GoogleOidcVerifier};
pub use nonce::{GoogleAuthChallengeStore, GoogleChallengeError};
