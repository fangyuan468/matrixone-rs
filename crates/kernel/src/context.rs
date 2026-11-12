//! Session state needed while evaluating a statement.

#[derive(Clone, Copy)]
pub(crate) struct EvalContext<'a> {
    pub database: &'a str,
    pub current_role: &'a str,
    pub tenant: u64,
    pub last_insert_id: u64,
    pub autocommit: bool,
    pub privilege_cache_enabled: bool,
    pub privilege_cache_global: bool,
    pub view_security_invoker: bool,
    pub time_zone: &'a crate::time_zone::TimeZone,
    pub password_policy: crate::password_policy::Policy,
    pub cancel: &'a std::sync::atomic::AtomicBool,
    pub like_patterns: &'a crate::like::Patterns,
}
