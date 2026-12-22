//! Provider abstraction over Apache OpenDAL, authentication orchestration,
//! and OS-credential-store-backed token lifecycle.

pub mod credentials;
pub mod dropbox;
pub mod error;
pub mod gdrive;
pub mod icloud;
pub mod loopback;
pub mod onedrive;
pub mod provider;
pub mod token;

pub use error::CloudError;
pub use provider::{AuthOutcome, ByteStream, CloudProvider};
