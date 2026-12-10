//! Platform-independent behavior shared by the Windows widget implementation.
//! These modules do not read the user's settings unless the caller explicitly
//! supplies the path; this makes migration and isolated testing possible.

pub mod edge;
pub mod settings;
