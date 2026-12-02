use crate::error::Error;
use crate::protocol::{DescribeResult, GenerateResult, GeneratedPage, RuntimeLimits, Spec};
use std::io::Write;
use std::os::fd::FromRawFd;

pub const BUILD_PHASE_ENV: &str = "BIFROST_PHASE";
pub const BUILD_FD_ENV: &str = "BIFROST_FD";

/// Returns `true` when the application is running inside a `bifrost build` or
/// `bifrost dev` metadata phase (`describe` or `generate`).
///
/// Check this immediately after `Bifrost::builder()...build().await?` and exit
/// cleanly before binding ports or opening databases.
pub fn building() -> bool {
    std::env::var(BUILD_PHASE_ENV)
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

pub fn active_phase() -> Option<String> {
    std::env::var(BUILD_PHASE_ENV)
        .ok()
        .filter(|v| !v.is_empty())
}

pub fn write_describe(
    spec: Spec,
    spec_hash: String,
    source_root: String,
    limits: RuntimeLimits,
) -> Result<(), Error> {
    let payload = DescribeResult {
        spec,
        spec_hash,
        source_root,
        limits,
    };
    write_phase_json(&payload)
}

pub fn write_generate(
    spec_hash: String,
    limits: RuntimeLimits,
    pages: Vec<GeneratedPage>,
) -> Result<(), Error> {
    let payload = GenerateResult {
        spec_hash,
        limits,
        pages,
    };
    write_phase_json(&payload)
}

fn write_phase_json<T: serde::Serialize>(value: &T) -> Result<(), Error> {
    let raw_fd = std::env::var(BUILD_FD_ENV)
        .map_err(|_| Error::new("missing BIFROST_FD for build phase"))?;
    let fd: i32 = raw_fd
        .parse()
        .map_err(|_| Error::new(format!("invalid build protocol file descriptor {raw_fd:?}")))?;
    if fd < 3 {
        return Err(Error::new(format!(
            "invalid build protocol file descriptor {raw_fd:?}"
        )));
    }
    // SAFETY: `bifrost build` passes an open write-end pipe at BIFROST_FD >= 3.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}
