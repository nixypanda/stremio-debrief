use serde_json::{Value, json};

use crate::support::mock_addon::MockAddon;

use super::normalize::{cors_headers, error_response, normalize_manifest};
use super::target::{SourceSpec, Target, TargetSpec};

async fn p01_manifest<T: Target>(target: &T) -> Value {
    let response = target.get("manifest.json").await;
    assert_eq!(response.status(), 200);
    let value: Value = response.json().await.expect("a manifest");
    normalize_manifest(&value, target.base_url(), target.token())
}

#[tokio::test]
#[ignore]
async fn p01_manifest_shape_and_types_union() {
    let addon = MockAddon::start().await;
    let spec = TargetSpec {
        sources: vec![SourceSpec {
            name: None,
            manifest_url: addon.manifest_url(),
            manifest: Some(json!({
                "id": "anime-source",
                "name": "Anime",
                "resources": ["stream"],
                "types": ["anime"]
            })),
        }],
        ..Default::default()
    };
    parity!(spec, p01_manifest);
}

async fn p02_errors_and_cors<T: Target>(target: &T) -> Value {
    let wrong_token = error_response(
        target
            .get_url(&format!("{}/wrong-token/manifest.json", target.base_url()))
            .await,
    )
    .await;
    let options = target.options("manifest.json").await;
    let options_status = options.status().as_u16();
    let options_cors = cors_headers(options.headers());
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let foreign_origin = error_response(
        target
            .post_origin(&format!("torrents/{hash}/pause"), "http://evil.example")
            .await,
    )
    .await;
    let uppercase_hash = error_response(
        target
            .post(&format!("torrents/{}/pause", hash.to_uppercase()))
            .await,
    )
    .await;
    let method = error_response(target.post("manifest.json").await).await;
    json!({
        "wrong_token": wrong_token,
        "options_status": options_status,
        "options_cors": options_cors,
        "foreign_origin": foreign_origin,
        "uppercase_hash": uppercase_hash,
        "method": method,
    })
}

#[tokio::test]
#[ignore]
async fn p02_wrong_token_options_origin_and_hash() {
    parity!(TargetSpec::default(), p02_errors_and_cors);
}
