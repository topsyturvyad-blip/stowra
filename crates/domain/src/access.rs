use serde::{Deserialize, Serialize};

use crate::{Error, Role, text};

/// What a user or an API key may do. Each stands alone: `manage` does not
/// include `work`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// Look at everything.
    Read,
    /// Receive, move, pick, count, issue.
    Work,
    /// Bring in orders, deliveries and materials; cancel orders.
    Import,
    /// Warehouses, stock owners, settings, corrections, closing counts, webhooks.
    Manage,
    /// See who did what.
    Audit,
    /// Users and API keys.
    Users,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    /// Of the account.
    Owner,
    Admin,
    Operator,
    /// Sees everything, changes nothing.
    Auditor,
}

impl Permission {
    pub const ALL: [Self; 6] = [
        Self::Read,
        Self::Work,
        Self::Import,
        Self::Manage,
        Self::Audit,
        Self::Users,
    ];
}

impl UserRole {
    pub fn permissions(self) -> &'static [Permission] {
        use Permission::*;
        match self {
            Self::Owner => &Permission::ALL,
            Self::Admin => &[Read, Work, Import, Manage, Audit],
            Self::Operator => &[Read, Work],
            Self::Auditor => &[Read, Audit],
        }
    }

    /// As whom this user scans serial numbers.
    pub fn scans_as(self) -> Result<Role, Error> {
        match self {
            Self::Owner | Self::Admin => Ok(Role::Admin),
            Self::Operator => Ok(Role::Operator),
            Self::Auditor => Err(Error::WrongScanner),
        }
    }
}

/// Nobody can give away more than they have.
pub fn check_grant(own: &[Permission], given: &[Permission]) -> Result<(), Error> {
    if given.iter().all(|permission| own.contains(permission)) {
        Ok(())
    } else {
        Err(Error::NotPossible {
            problem: "you cannot give rights that you do not have",
        })
    }
}

/// Case does not matter in a login.
pub fn clean_login(login: &str) -> Result<String, Error> {
    Ok(text::required("login", login)?.to_lowercase())
}

pub fn check_password(password: &str) -> Result<(), Error> {
    match password.chars().count() {
        10..=200 => Ok(()),
        _ => Err(Error::NotPossible {
            problem: "a password has 10 to 200 characters",
        }),
    }
}
