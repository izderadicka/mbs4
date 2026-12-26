use mbs4_e2e_tests::{prepare_env, spawn_server};
use reqwest::StatusCode;
use tracing::info;
use tracing_test::traced_test;

#[tokio::test]
#[traced_test]
async fn test_health() {
    let (args, mut _config_guard) = prepare_env("test_health").await.unwrap();
    let base_url = args.base_url.clone();

    spawn_server(args, &mut _config_guard).await.unwrap();

    let client = reqwest::Client::new();

    let url = base_url.join("health").unwrap();
    let response = client.get(url).send().await.unwrap();
    info! {"Response: {:#?}", response};
    assert!(response.status().is_success());
}

#[tokio::test]
#[traced_test]
async fn test_oauth_discovery_is_not_answered_by_static_files() {
    let static_dir = tempfile::tempdir().unwrap();
    std::fs::write(static_dir.path().join("index.html"), "app").unwrap();
    let (mut args, mut _config_guard) =
        prepare_env("test_oauth_discovery_is_not_answered_by_static_files")
            .await
            .unwrap();
    args.static_dir = Some(static_dir.path().to_path_buf());
    let base_url = args.base_url.clone();
    spawn_server(args, &mut _config_guard).await.unwrap();

    let status = async |path: &str| {
        let url = base_url.join(path).unwrap();
        reqwest::get(url).await.unwrap().status()
    };
    assert_eq!(status("some/page").await, StatusCode::OK);
    for path in [
        ".well-known/oauth-protected-resource",
        ".well-known/oauth-protected-resource/mcp",
        ".well-known/oauth-authorization-server",
        ".well-known/openid-configuration",
    ] {
        assert_eq!(status(path).await, StatusCode::NOT_FOUND, "{path}");
    }
}
