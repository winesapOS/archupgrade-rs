#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[must_use]
pub fn version_banner() -> String {
    format!("archupgrade {}", version())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_banner_includes_crate_version() {
        let banner = version_banner();
        assert!(banner.starts_with("archupgrade "));
        assert!(banner.ends_with(version()));
    }
}
