use std::sync::LazyLock;

use argon2::{
    Argon2, PasswordHasher, PasswordVerifier,
    password_hash::{PasswordHash, SaltString, rand_core::OsRng},
};
use axum::{
    extract::{FromRequestParts, Path},
    http::{header::AUTHORIZATION, request::Parts},
};
use stowra_db::{Actor, Db};
use stowra_domain::{OrganizationId, Permission};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{App, error::ApiError};

/// The caller holds the platform's admin token.
pub struct Admin;

/// Anybody with a valid session or API key.
pub struct Caller {
    pub actor: Actor,
    pub token: String,
    /// Notes the caller as the author of every change.
    pub db: Db,
}

macro_rules! permissions {
    ($($name:ident),+) => {$(
        #[doc = concat!("The caller has the permission `", stringify!($name), "`.")]
        pub struct $name {
            pub org: OrganizationId,
            pub db: Db,
        }

        impl FromRequestParts<App> for $name {
            type Rejection = ApiError;

            async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, ApiError> {
                let caller = Caller::from_request_parts(parts, app).await?;
                caller.check(Permission::$name)?;
                Ok(Self { org: caller.actor.organization_id, db: caller.db })
            }
        }
    )+};
}
permissions!(Read, Work, Import, Manage, Audit);

/// The caller may work, and it matters who it is.
pub struct Worker(pub Caller);
/// The caller has the permission `Users`; their own rights limit what they
/// can give to others.
pub struct Users(pub Caller);

macro_rules! callers {
    ($($name:ident: $permission:ident),+) => {$(
        impl FromRequestParts<App> for $name {
            type Rejection = ApiError;

            async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, ApiError> {
                let caller = Caller::from_request_parts(parts, app).await?;
                caller.check(Permission::$permission)?;
                Ok(Self(caller))
            }
        }
    )+};
}
callers!(Worker: Work, Users: Users);

impl Caller {
    pub fn check(&self, permission: Permission) -> Result<(), ApiError> {
        if self.actor.permissions.contains(&permission) {
            Ok(())
        } else {
            Err(ApiError::Forbidden)
        }
    }
}

/// `stw_<organization>_<secret>`: the first half says whose data to open, the
/// second (two random UUIDs, 244 bits) proves the right to it.
pub fn new_token(org: OrganizationId) -> String {
    format!("stw_{}_{}", org.0.simple(), new_secret())
}

pub fn new_secret() -> String {
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    format!("{}{}", a.simple(), b.simple())
}

fn bearer(parts: &Parts) -> Result<&str, ApiError> {
    parts
        .headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "))
        .ok_or(ApiError::Unauthorized)
}

impl FromRequestParts<App> for Admin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, ApiError> {
        let (given, expected) = (bearer(parts)?.as_bytes(), app.admin_token.as_bytes());
        // Looks at every byte, so timing does not tell how much was right.
        let difference = given.iter().zip(expected).fold(0, |d, (a, b)| d | (a ^ b));
        if given.len() == expected.len() && difference == 0 {
            Ok(Self)
        } else {
            Err(ApiError::Unauthorized)
        }
    }
}

impl FromRequestParts<App> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, ApiError> {
        let token = bearer(parts)?.to_owned();
        let org = token
            .strip_prefix("stw_")
            .and_then(|rest| rest.split_once('_'))
            .and_then(|(org, _)| org.parse().ok())
            .map(OrganizationId)
            .ok_or(ApiError::Unauthorized)?;
        let actor = app.db.actor(org, &token).await?;
        let actor = actor.ok_or(ApiError::Unauthorized)?;
        Ok(Self {
            db: app.db.acting_as(actor.id),
            actor,
            token,
        })
    }
}

/// Hashing takes 19 MB and a good part of a CPU core, on purpose; so only a
/// few run at a time.
static HASHING: Semaphore = Semaphore::const_new(4);

async fn hashing<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let _place = HASHING.acquire().await.ok()?;
    tokio::task::spawn_blocking(work).await.ok()
}

pub async fn hash_password(password: String) -> Result<String, ApiError> {
    let hash = hashing(move || {
        let salt = SaltString::generate(&mut OsRng);
        let hash = Argon2::default().hash_password(password.as_bytes(), &salt);
        hash.map(|hash| hash.to_string()).ok()
    });
    hash.await.flatten().ok_or(ApiError::Internal)
}

/// Without a hash (no such user) it takes just as long, so that nobody can
/// find out which users exist.
pub async fn password_is_right(password: String, hash: Option<String>) -> bool {
    static NOBODY: LazyLock<Option<String>> = LazyLock::new(|| {
        let salt = SaltString::generate(&mut OsRng);
        let hash = Argon2::default().hash_password(b"nobody", &salt);
        hash.map(|hash| hash.to_string()).ok()
    });
    let check = hashing(move || {
        let known = hash.is_some();
        let hash = hash.or_else(|| NOBODY.clone()).unwrap_or_default();
        let right = PasswordHash::new(&hash)
            .and_then(|hash| Argon2::default().verify_password(password.as_bytes(), &hash));
        known && right.is_ok()
    });
    check.await.unwrap_or(false)
}

/// The id in the path of a request.
pub type Id = Path<Uuid>;
