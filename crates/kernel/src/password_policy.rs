//! Password validation policy; passwords are never included in errors or persisted here.
use unicode_general_category::{GeneralCategory, get_general_category};

pub(crate) struct Spec {
    pub name: &'static str,
    pub default: u64,
    pub max: u64,
    pub boolean: bool,
}

pub(crate) const SPECS: [Spec; 12] = [
    Spec {
        name: "validate_password",
        default: 0,
        max: 1,
        boolean: true,
    },
    Spec {
        name: "validate_password.check_user_name",
        default: 1,
        max: 1,
        boolean: true,
    },
    Spec {
        name: "validate_password.changed_characters_percentage",
        default: 0,
        max: 100,
        boolean: false,
    },
    Spec {
        name: "validate_password.policy",
        default: 0,
        max: 1,
        boolean: false,
    },
    Spec {
        name: "validate_password.length",
        default: 8,
        max: 1024,
        boolean: false,
    },
    Spec {
        name: "validate_password.mixed_case_count",
        default: 1,
        max: 128,
        boolean: false,
    },
    Spec {
        name: "validate_password.number_count",
        default: 1,
        max: 128,
        boolean: false,
    },
    Spec {
        name: "validate_password.special_char_count",
        default: 1,
        max: 128,
        boolean: false,
    },
    Spec {
        name: "connection_control_failed_connections_threshold",
        default: 3,
        max: u32::MAX as u64,
        boolean: false,
    },
    Spec {
        name: "connection_control_max_connection_delay",
        default: 0,
        max: i32::MAX as u64,
        boolean: false,
    },
    Spec {
        name: "password_history",
        default: 0,
        max: u32::MAX as u64,
        boolean: false,
    },
    Spec {
        name: "password_reuse_interval",
        default: 0,
        max: u32::MAX as u64,
        boolean: false,
    },
];

#[derive(Clone, Copy)]
pub(crate) struct Policy(pub [u64; 12]);

impl Default for Policy {
    fn default() -> Self {
        Self(SPECS.each_ref().map(|spec| spec.default))
    }
}

pub(crate) fn index(name: &str) -> Option<usize> {
    SPECS
        .iter()
        .position(|spec| spec.name.eq_ignore_ascii_case(name))
}

impl Policy {
    pub(crate) fn validate(
        self,
        password: &str,
        target: &str,
        actor: &str,
    ) -> std::result::Result<(), &'static str> {
        if self.0[0] == 0 {
            return Ok(());
        }
        if self.0[1] != 0
            && [target, actor]
                .iter()
                .filter(|name| !name.is_empty())
                .any(|name| {
                    password == *name
                        || password.as_bytes().iter().copied().eq(name
                            .as_bytes()
                            .iter()
                            .rev()
                            .copied())
                })
        {
            return Err("password equals a user name or its reverse");
        }
        let mut lower = 0_u64;
        let mut upper = 0_u64;
        let mut number = 0_u64;
        let mut special = 0_u64;
        for c in password.chars() {
            if c.is_uppercase() {
                upper += 1;
            } else if c.is_lowercase() {
                lower += 1;
            } else if get_general_category(c) == GeneralCategory::DecimalNumber {
                number += 1;
            } else {
                special += 1;
            }
        }
        if !password.is_empty() && (lower + upper) * 100 / (password.len() as u64) < self.0[2] {
            return Err("password does not contain enough changed characters");
        }
        if password.chars().count() < self.0[4] as usize {
            return Err("password is too short");
        }
        if self.0[3] != 0 {
            if lower < self.0[5] {
                return Err("password does not meet lowercase requirements");
            }
            if upper < self.0[5] {
                return Err("password does not meet uppercase requirements");
            }
            if number < self.0[6] {
                return Err("password does not meet number requirements");
            }
            if special < self.0[7] {
                return Err("password does not meet special character requirements");
            }
        }
        Ok(())
    }
}
