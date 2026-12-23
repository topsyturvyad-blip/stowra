//! The description of the API, made from the code itself.

use aide::{
    OperationInput, OperationOutput,
    axum::ApiRouter,
    generate::GenContext,
    openapi::{Info, OpenApi, Operation, Response as Described},
    transform::TransformOperation,
};
use axum::{
    Router,
    extract::State,
    http::{
        StatusCode,
        header::{CONTENT_DISPOSITION, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
    routing::get,
};
use schemars::JsonSchema;
use serde_json::{Value, json};

use crate::{
    App,
    auth::{Admin, Audit, Caller, Import, Manage, Read, Users, Work, Worker},
    error::ApiError,
};

const ABOUT: &str = "\
Send `Authorization: Bearer <token>`, with a token from `/v1/login` or an API key. Each request \
says which permission it needs: `read`, `work`, `import`, `manage`, `audit` or `users`.

Where a request has an `id` of its own, send a new UUID in it. Then it is safe to repeat the \
request after a lost connection: it is done only once.

Every error has a `code` for programs and a `message` for people. Some have more details, e.g. \
`requested` and `available`.

Webhooks are POST requests with `{\"id\", \"event\", \"created_at\", \"data\"}` and the header \
`Stowra-Signature: t=<unix time>,v1=<hex>`: HMAC-SHA256 of `<unix time>.<body>` with the secret of \
the webhook. Check it, and refuse old times. Answer 2xx within 10 seconds. An event can come \
twice, with the same `id`, and not in order.";

/// One line on what a request does.
pub(crate) fn about(text: &str) -> impl FnOnce(TransformOperation) -> TransformOperation {
    move |operation| operation.summary(text)
}

/// `201` with the new thing in it.
pub struct New<T>(pub T);

impl<T: serde::Serialize> IntoResponse for New<T> {
    fn into_response(self) -> Response {
        (StatusCode::CREATED, axum::Json(self.0)).into_response()
    }
}

impl<T: JsonSchema> OperationOutput for New<T> {
    type Inner = T;

    fn operation_response(ctx: &mut GenContext, operation: &mut Operation) -> Option<Described> {
        axum::Json::<T>::operation_response(ctx, operation)
    }

    fn inferred_responses(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Vec<(Option<u16>, Described)> {
        let response = Self::operation_response(ctx, operation);
        response
            .map(|response| (Some(201), response))
            .into_iter()
            .collect()
    }
}

/// `201` if the thing is new, `200` if it was there already.
pub struct Saved<T> {
    pub new: bool,
    pub value: T,
}

impl<T: serde::Serialize> IntoResponse for Saved<T> {
    fn into_response(self) -> Response {
        match self.new {
            true => New(self.value).into_response(),
            false => axum::Json(self.value).into_response(),
        }
    }
}

impl<T: JsonSchema> OperationOutput for Saved<T> {
    type Inner = T;

    fn operation_response(ctx: &mut GenContext, operation: &mut Operation) -> Option<Described> {
        axum::Json::<T>::operation_response(ctx, operation)
    }

    fn inferred_responses(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Vec<(Option<u16>, Described)> {
        let codes = [200, 201].into_iter();
        codes
            .filter_map(|code| Some((Some(code), Self::operation_response(ctx, operation)?)))
            .collect()
    }
}

/// `204`: done, and there is nothing to say.
pub struct Done;

impl IntoResponse for Done {
    fn into_response(self) -> Response {
        StatusCode::NO_CONTENT.into_response()
    }
}

impl OperationOutput for Done {
    type Inner = ();

    fn operation_response(_: &mut GenContext, _: &mut Operation) -> Option<Described> {
        Some(Described {
            description: "done".into(),
            ..Default::default()
        })
    }

    fn inferred_responses(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Vec<(Option<u16>, Described)> {
        let response = Self::operation_response(ctx, operation);
        response
            .map(|response| (Some(204), response))
            .into_iter()
            .collect()
    }
}

/// The shape of every error.
#[derive(JsonSchema)]
#[allow(dead_code)]
pub struct Problem {
    /// For programs, e.g. `insufficient_stock`.
    code: String,
    /// For people.
    message: String,
}

impl OperationOutput for ApiError {
    type Inner = Problem;

    fn operation_response(ctx: &mut GenContext, operation: &mut Operation) -> Option<Described> {
        axum::Json::<Problem>::operation_response(ctx, operation)
    }

    fn inferred_responses(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Vec<(Option<u16>, Described)> {
        let response = Self::operation_response(ctx, operation);
        response
            .map(|response| (None, response))
            .into_iter()
            .collect()
    }
}

fn needs(operation: &mut Operation, right: &str) {
    operation.security = vec![[("token".to_owned(), vec![])].into_iter().collect()];
    if !right.is_empty() {
        operation.description = Some(format!("Needs {right}."));
    }
}

macro_rules! needs {
    ($($extractor:ident: $right:literal),+ $(,)?) => {$(
        impl OperationInput for $extractor {
            fn operation_input(_: &mut GenContext, operation: &mut Operation) {
                needs(operation, $right);
            }
        }
    )+};
}
needs!(
    Read: "the permission `read`",
    Work: "the permission `work`",
    Worker: "the permission `work`",
    Import: "the permission `import`",
    Manage: "the permission `manage`",
    Audit: "the permission `audit`",
    Users: "the permission `users`",
    Admin: "the admin token of the platform",
    Caller: "",
);

/// A file for a spreadsheet.
pub struct Csv {
    pub name: String,
    pub text: String,
}

impl IntoResponse for Csv {
    fn into_response(self) -> Response {
        let name = format!("attachment; filename=\"{}\"", self.name);
        let headers = [
            (CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
            (CONTENT_DISPOSITION, name),
        ];
        (headers, self.text).into_response()
    }
}

impl OperationOutput for Csv {
    type Inner = String;

    fn operation_response(_: &mut GenContext, _: &mut Operation) -> Option<Described> {
        Some(Described {
            description: "a CSV file".into(),
            content: [("text/csv".to_owned(), Default::default())]
                .into_iter()
                .collect(),
            ..Default::default()
        })
    }

    fn inferred_responses(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Vec<(Option<u16>, Described)> {
        let response = Self::operation_response(ctx, operation);
        response
            .map(|response| (Some(200), response))
            .into_iter()
            .collect()
    }
}

/// Ends the building of the API: adds `/openapi.json`.
pub(crate) fn describe(api: ApiRouter<App>) -> Router<App> {
    let mut description = OpenApi {
        info: Info {
            title: "Stowra".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: Some(ABOUT.into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let router = api.finish_api(&mut description);
    let mut description = json!(description);
    description["components"]["securitySchemes"]["token"] =
        json!({ "type": "http", "scheme": "bearer" });
    if let Some(paths) = description["paths"].as_object_mut() {
        for (path, methods) in paths {
            add_path_parameters(path, methods);
        }
    }
    let text: &'static str = description.to_string().leak(); // once per server
    let serve = async move |_: State<App>| ([(CONTENT_TYPE, "application/json")], text);
    router.route("/openapi.json", get(serve))
}

/// `aide` knows them only for structs, and ours are single ids.
fn add_path_parameters(path: &str, methods: &mut Value) {
    let names = path.split('/').filter_map(|part| {
        let name = part.strip_prefix('{')?;
        name.strip_suffix('}')
    });
    let parameters: Vec<Value> = names
        .map(|name| {
            let mut schema = json!({ "type": "string" });
            if name == "id" {
                schema["format"] = "uuid".into();
            }
            json!({ "name": name, "in": "path", "required": true, "schema": schema })
        })
        .collect();
    let group = path.trim_start_matches("/v1/").split('/').next();
    for operation in methods
        .as_object_mut()
        .into_iter()
        .flat_map(|m| m.values_mut())
    {
        operation["tags"] = json!([group]);
        let mut all = parameters.clone();
        all.extend(
            operation["parameters"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        operation["parameters"] = all.into();
    }
}
