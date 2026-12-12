#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used)]

/// Formats a byte count as gibibytes with one decimal place.
pub fn format_gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

/// Formats a mebibyte count, switching to gibibytes at 1 GiB.
pub fn format_mib(mib: u64) -> String {
    if mib >= 1024 {
        format!("{:.1} GiB", mib as f64 / 1024.0)
    } else {
        format!("{mib} MiB")
    }
}
