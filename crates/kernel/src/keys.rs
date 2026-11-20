// SQL identifiers cannot contain the marker. The system tenant keeps existing
// keys, while every other tenant has a disjoint, fixed-width numeric prefix.
pub(crate) fn prefix(tenant: u64) -> String {
    if tenant == 0 {
        String::new()
    } else {
        format!("\x01{tenant:016x}/")
    }
}

pub(crate) fn tenant_key(tenant: u64, name: &str) -> String {
    format!("{}{name}", prefix(tenant))
}
