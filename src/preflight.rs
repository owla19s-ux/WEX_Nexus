//! Compare proposed calls to the caller's live catalog. No request is dispatched.
use crate::{authenticate, generation_token, grants, permitted, workspace, Reply, Server};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    calls: Vec<Call>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    method: String,
    path: String,
    headers: Pins,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Pins {
    #[serde(rename = "X-Nexus-Generation")]
    generation: String,
    #[serde(
        rename = "X-Nexus-Composition-Revision",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::explicit_id"
    )]
    revision: Option<String>,
}

pub async fn validate(State(server): State<Server>, req: Request) -> Reply<serde_json::Value> {
    let owner = authenticate(&server, req.headers(), req.uri())?;
    let invalid = (StatusCode::BAD_REQUEST, "invalid_plan");
    if req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_none_or(|v| !v.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected_json"));
    }
    let bytes = to_bytes(req.into_body(), 32768)
        .await
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "plan_too_large"))?;
    let proposal: Proposal = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    if !(1..=32).contains(&proposal.calls.len()) {
        return Err(invalid);
    }
    let workspace = server.runtime.acquire()?;
    let policy = grants(&server).await?;
    let scope = server.runtime.validate(&workspace)?;
    let denied = (StatusCode::FORBIDDEN, "unavailable_call");
    let mut review = vec![];
    for call in proposal.calls {
        let parts: Vec<_> = call.path.split('/').collect();
        let ["", "invoke", name, version, reference] = parts.as_slice() else {
            return Err(invalid);
        };
        if call.method != "GET" {
            return Err(invalid);
        }
        let run = workspace
            .runs
            .iter()
            .find(|r| r.id == *reference)
            .ok_or(denied)?;
        let bound = workspace::BoundRun::acquire(&scope, run).ok_or(denied)?;
        let actions = permitted(&bound.run, owner, policy.as_ref());
        let generation = generation_token(policy.as_ref().and_then(|p| p.get(&run.id)));
        let published = if let Some(id) = name.strip_prefix("composition.") {
            let recipe = workspace
                .recipes
                .as_ref()
                .and_then(|c| c.get(id))
                .filter(|r| r.allowed(&actions) && *version == "1")
                .ok_or(denied)?;
            recipe.contract(&run.id, &generation)
        } else {
            server
                .runtime
                .contracts
                .discover(&run.id, &generation, &actions, true)
                .into_iter()
                .find(|v| v["request"]["path"] == call.path)
                .ok_or(denied)?
        };
        if published["request"]["headers"] != json!(call.headers) {
            return Err((StatusCode::CONFLICT, "stale_response"));
        }
        review.push(published);
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"calls":review,"executed":false,"authorization_granted":false})),
    ))
}
