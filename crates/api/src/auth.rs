use axum::{
    extract::FromRequestParts,
    http::{header::AUTHORIZATION, request::Parts},
};
use stowra_domain::OrganizationId;
use uuid::Uuid;

use crate::{App, error::ApiError};

/// The caller holds the platform's admin token.
pub struct Admin;

/// The organization whose API key the caller holds.
pub struct Tenant(pub OrganizationId);

/// `stw_<organization>_<secret>`: the first half says whose data to open, the
/// second (two random UUIDs, 244 bits) proves the right to it.
pub fn new_api_key(org: OrganizationId) -> String {
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    format!("stw_{}_{}{}", org.0.simple(), a.simple(), b.simple())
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

impl FromRequestParts<App> for Tenant {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, ApiError> {
        let key = bearer(parts)?;
        let org = key
            .strip_prefix("stw_")
            .and_then(|rest| rest.split_once('_'))
            .and_then(|(org, _)| org.parse().ok())
            .map(OrganizationId)
            .ok_or(ApiError::Unauthorized)?;
        if app.db.api_key_is_valid(org, key).await? {
            Ok(Self(org))
        } else {
            Err(ApiError::Unauthorized)
        }
    }
}
