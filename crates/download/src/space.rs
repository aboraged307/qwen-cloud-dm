//! Available-space queries for the disk-space preflight.

use std::path::Path;

/// Bytes available to an unprivileged user on the filesystem holding `path`.
pub fn available_bytes(path: &Path) -> std::io::Result<u64> {
    let stat = rustix::fs::statvfs(path)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_positive_space_for_tmp() {
        let dir = std::env::temp_dir();
        let avail = available_bytes(&dir).expect("statvfs");
        assert!(avail > 0);
    }
}
