mod bundle;
pub mod compat;
pub mod control;
pub mod model;

use std::ffi::{OsStr, OsString};

#[cfg(unix)]
pub fn raw(value: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    value.as_bytes().to_vec()
}
#[cfg(unix)]
pub fn os(value: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStrExt;
    OsStr::from_bytes(value).to_owned()
}
#[cfg(not(unix))]
pub fn raw(value: &OsStr) -> Vec<u8> {
    value.to_string_lossy().into_owned().into_bytes()
}
#[cfg(not(unix))]
pub fn os(value: &[u8]) -> OsString {
    String::from_utf8_lossy(value).into_owned().into()
}
pub mod cli;
pub mod completion;
pub mod executor;
mod fast;
pub mod field_regex;
pub mod input;
pub mod joblog;
pub mod limits;
pub mod output;
pub mod platform;
pub mod predicate;
pub mod results;
pub mod scheduler;
pub mod semaphore;
pub mod tee;
pub mod template;
pub mod terminal;
pub mod ui;
mod workdir;
