//! Binary integrity and Windows Authenticode verification gates.

pub mod authenticode;

pub use authenticode::{
    verify_pe_signature, ReleaseBinaryCheck, SignaturePolicy, SignatureStatus,
    EXPECTED_PUBLISHER_SHA256, RELEASE_SIGNED_BINARIES,
};
