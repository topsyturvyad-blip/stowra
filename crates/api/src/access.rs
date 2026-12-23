//! Logging in, users, API keys, webhooks, and who did what.

use aide::axum::{
    ApiRouter,
    routing::{delete_with, get_with, post_with, put_with},
};
use axum::extract::{Path, Query, State};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use stowra_db::*;
use stowra_domain::*;

use crate::{
    Answer, App, Created, Json,
    auth::{
        Audit, Caller, Id, Manage, Read, Users, hash_password, new_secret, new_token,
        password_is_right,
    },
    created,
    error::ApiError,
    openapi::{Done, about},
    webhooks::check_url,
};

pub(crate) fn routes() -> ApiRouter<App> {
    ApiRouter::new()
        .api_route(
            "/v1/login",
            post_with(login, about("Log in; the token is good for 24 hours")),
        )
        .api_route("/v1/logout", post_with(logout, about("End this session")))
        .api_route("/v1/me", get_with(me, about("Who am I, and what may I do")))
        .api_route(
            "/v1/me/password",
            put_with(
                change_own_password,
                about("Change one's own password; ends all one's sessions"),
            ),
        )
        .api_route(
            "/v1/users",
            get_with(list_users, about("All users")).post_with(create_user, about("Add a user")),
        )
        .api_route(
            "/v1/users/{id}",
            put_with(
                change_user,
                about("Change a user's name, role or password, or switch the user off"),
            ),
        )
        .api_route(
            "/v1/api-keys",
            get_with(list_api_keys, about("All API keys, without their tokens")).post_with(
                create_api_key,
                about("Make an API key; its token is shown only once"),
            ),
        )
        .api_route(
            "/v1/api-keys/{id}",
            delete_with(delete_api_key, about("Take an API key back")),
        )
        .api_route(
            "/v1/audit",
            get_with(audit, about("Who changed what, the newest first")),
        )
        .api_route(
            "/v1/warehouses/{id}/movements",
            get_with(
                movements,
                about("The stock ledger of a warehouse, the newest first"),
            ),
        )
        .api_route(
            "/v1/webhooks",
            get_with(list_webhooks, about("All webhooks")).post_with(
                create_webhook,
                about("Add a webhook; its secret is shown only once"),
            ),
        )
        .api_route(
            "/v1/webhooks/{id}",
            delete_with(
                delete_webhook,
                about("Remove a webhook, with everything still to be sent to it"),
            ),
        )
        .api_route(
            "/v1/webhooks/{id}/deliveries",
            get_with(
                webhook_deliveries,
                about("The last 100 events of a webhook and how sending them went"),
            ),
        )
        .api_route(
            "/v1/webhook-deliveries/{id}/retry",
            post_with(retry_delivery, about("Send an event again")),
        )
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Login {
    organization_id: OrganizationId,
    login: String,
    password: String,
}

#[derive(Serialize, schemars::JsonSchema)]
struct Session {
    token: String,
    expires_at: DateTime<Utc>,
}

async fn login(State(app): State<App>, Json(body): Json<Login>) -> Answer<Session> {
    let org = body.organization_id;
    let check = app.db.login_check(org, &body.login).await?;
    let hash = check.as_ref().map(|check| check.password_hash.clone());
    let right = password_is_right(body.password, hash).await;
    let Some(check) = check else {
        return Err(ApiError::Unauthorized);
    };
    if !right {
        app.db.login_failed(org, check.user).await?;
        return Err(ApiError::Unauthorized);
    }
    let token = new_token(org);
    let expires_at = app.db.open_session(org, check.user, &token).await?;
    Ok(axum::Json(Session { token, expires_at }))
}

async fn logout(caller: Caller) -> Result<Done, ApiError> {
    let org = caller.actor.organization_id;
    caller.db.close_session(org, &caller.token).await?;
    Ok(Done)
}

async fn me(caller: Caller) -> Answer<Actor> {
    Ok(axum::Json(caller.actor))
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct OwnPassword {
    old: String,
    new: String,
}

/// Logs the user out everywhere, here too.
async fn change_own_password(
    caller: Caller,
    Json(body): Json<OwnPassword>,
) -> Result<Done, ApiError> {
    check_password(&body.new)?;
    let actor = &caller.actor;
    if actor.role.is_none() {
        return Err(ApiError::Forbidden);
    }
    let hash = caller
        .db
        .password_hash(actor.organization_id, actor.id)
        .await?;
    if !password_is_right(body.old, Some(hash)).await {
        return Err(ApiError::Forbidden);
    }
    let change = UserChange {
        password_hash: Some(hash_password(body.new).await?),
        ..Default::default()
    };
    caller.db.change_user(actor, actor.id, &change).await?;
    Ok(Done)
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewUser {
    login: String,
    name: String,
    role: UserRole,
    password: String,
}

async fn create_user(Users(caller): Users, Json(body): Json<NewUser>) -> Created<UserView> {
    check_password(&body.password)?;
    let hash = hash_password(body.password).await?;
    let user = caller
        .db
        .create_user(&caller.actor, &body.login, &body.name, body.role, &hash);
    created(user.await?)
}

async fn list_users(Users(caller): Users) -> Answer<Vec<UserView>> {
    Ok(axum::Json(
        caller.db.users(caller.actor.organization_id).await?,
    ))
}

/// Fields left out stay as they are.
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ChangedUser {
    name: Option<String>,
    role: Option<UserRole>,
    active: Option<bool>,
    password: Option<String>,
}

async fn change_user(
    Users(caller): Users,
    Path(id): Id,
    Json(body): Json<ChangedUser>,
) -> Answer<UserView> {
    let password_hash = match body.password {
        Some(password) => {
            check_password(&password)?;
            Some(hash_password(password).await?)
        }
        None => None,
    };
    let change = UserChange {
        name: body.name,
        role: body.role,
        active: body.active,
        password_hash,
    };
    Ok(axum::Json(
        caller.db.change_user(&caller.actor, id, &change).await?,
    ))
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewApiKey {
    name: String,
    permissions: Vec<Permission>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct ApiKeyCreated {
    #[serde(flatten)]
    key: ApiKeyView,
    /// Shown only this once.
    token: String,
}

async fn create_api_key(
    Users(caller): Users,
    Json(body): Json<NewApiKey>,
) -> Created<ApiKeyCreated> {
    let token = new_token(caller.actor.organization_id);
    let key = caller
        .db
        .create_api_key(&caller.actor, &body.name, &body.permissions, &token)
        .await?;
    created(ApiKeyCreated { key, token })
}

async fn list_api_keys(Users(caller): Users) -> Answer<Vec<ApiKeyView>> {
    Ok(axum::Json(
        caller.db.api_keys(caller.actor.organization_id).await?,
    ))
}

async fn delete_api_key(Users(caller): Users, Path(id): Id) -> Result<Done, ApiError> {
    let org = caller.actor.organization_id;
    caller.db.delete_api_key(org, id).await?;
    Ok(Done)
}

async fn audit(
    Audit { org, db }: Audit,
    Query(filter): Query<HistoryFilter>,
) -> Answer<Vec<AuditRow>> {
    Ok(axum::Json(db.audit(org, &filter).await?))
}

async fn movements(
    Read { org, db }: Read,
    Path(warehouse): Path<WarehouseId>,
    Query(filter): Query<HistoryFilter>,
) -> Answer<Vec<MovementRow>> {
    Ok(axum::Json(db.movements(org, warehouse, &filter).await?))
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewWebhook {
    url: String,
    events: Vec<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct WebhookCreated {
    #[serde(flatten)]
    webhook: WebhookView,
    /// Shown only this once. Every request is signed with it.
    secret: String,
}

async fn create_webhook(
    Manage { org, db }: Manage,
    State(app): State<App>,
    Json(body): Json<NewWebhook>,
) -> Created<WebhookCreated> {
    check_url(&body.url, app.private_webhooks)?;
    let secret = new_secret();
    let webhook = db.create_webhook(org, &body.url, &body.events, &secret);
    created(WebhookCreated {
        webhook: webhook.await?,
        secret,
    })
}

async fn list_webhooks(Manage { org, db }: Manage) -> Answer<Vec<WebhookView>> {
    Ok(axum::Json(db.webhooks(org).await?))
}

async fn delete_webhook(Manage { org, db }: Manage, Path(id): Id) -> Result<Done, ApiError> {
    db.delete_webhook(org, id).await?;
    Ok(Done)
}

async fn webhook_deliveries(
    Manage { org, db }: Manage,
    Path(id): Id,
) -> Answer<Vec<WebhookDeliveryView>> {
    Ok(axum::Json(db.webhook_deliveries(org, id).await?))
}

async fn retry_delivery(Manage { org, db }: Manage, Path(id): Id) -> Result<Done, ApiError> {
    db.retry_delivery(org, id).await?;
    Ok(Done)
}
