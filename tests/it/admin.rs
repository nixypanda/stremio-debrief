use serde_json::Value;

use super::support::server::{TestConfig, TestServer};

#[tokio::test]
async fn http_manifest_and_token_gate() {
    let server = TestServer::start(TestConfig::default()).await;
    let response = server.get("manifest.json").await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let manifest: Value = response.json().await.unwrap();
    assert_eq!(manifest["id"], "local.stremio.cache");
    assert_eq!(manifest["resources"], serde_json::json!(["stream"]));
    assert_eq!(manifest["catalogs"], serde_json::json!([]));
    assert_eq!(manifest["behaviorHints"]["configurable"], true);
    assert_eq!(manifest["behaviorHints"]["p2p"], true);
    assert_eq!(
        manifest["logo"],
        format!("{}/assets/logo.png", server.url("").trim_end_matches('/'))
    );
    let types: Vec<&str> = manifest["types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|kind| kind.as_str().unwrap())
        .collect();
    assert_eq!(types, ["movie", "series", "anime", "other"]);

    let wrong = server
        .client()
        .get(format!(
            "{}/wrong-token-0123456789abcdef/manifest.json",
            server.base_url()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::NOT_FOUND);
    let body: Value = wrong.json().await.unwrap();
    assert_eq!(body, serde_json::json!({ "error": "Not found." }));

    server.shutdown().await;
}
