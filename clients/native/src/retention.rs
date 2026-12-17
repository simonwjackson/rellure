use reader_library::LiveConfig;
use std::ffi::OsString;

/// Only unmarked downloads count against this device's allowance. Reject a
/// bad setting before opening the store: opening can evict old downloads.
pub fn configure(config: &mut LiveConfig, value: Option<OsString>) -> Result<(), &'static str> {
    let Some(value) = value else { return Ok(()) };
    config.cache_bytes = value
        .to_str()
        .and_then(|s| s.parse::<u64>().ok())
        .and_then(|mib| mib.checked_mul(1024 * 1024))
        .ok_or("READER_CACHE_MIB must be a non-negative whole number of MiB that fits in bytes")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_belongs_to_one_device() {
        let mut phone = LiveConfig::default();
        let original = phone.cache_bytes;
        configure(&mut phone, None).unwrap();
        assert_eq!(phone.cache_bytes, original);
        configure(&mut phone, Some("64".into())).unwrap();
        assert_eq!(phone.cache_bytes, 64 * 1024 * 1024);
        configure(&mut phone, Some("0".into())).unwrap();
        assert_eq!(phone.cache_bytes, 0);
        assert_eq!(LiveConfig::default().cache_bytes, original);
    }

    #[test]
    fn invalid_limits_do_not_clear_the_cache() {
        let mut config = LiveConfig::default();
        let original = config.cache_bytes;
        for invalid in ["", "-1", "1.5", "64 MB", "17592186044416"] {
            assert!(configure(&mut config, Some(invalid.into())).is_err());
            assert_eq!(config.cache_bytes, original);
        }
    }
}
