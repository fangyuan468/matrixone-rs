//! Rust database kernel boundary. SQL and storage are not implemented yet.
//!
//! Planned modules and their dependencies are specified in docs/code-layout.md.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Feature bits stay zero until the corresponding external contracts pass.
pub const IMPLEMENTED_FEATURES: u64 = 0;

#[cfg(test)]
mod tests {
    #[test]
    fn architecture_stage_does_not_advertise_sql_support() {
        assert_eq!(super::IMPLEMENTED_FEATURES, 0);
    }
}
