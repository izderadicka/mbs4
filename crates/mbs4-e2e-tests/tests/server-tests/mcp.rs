use std::time::Duration;

use mbs4_app::state::AppState;
use mbs4_auth::mcp::{DownloadKind, McpTokenManager};
use mbs4_e2e_tests::{
    ConfigGuard, TestUser, launch_env, prepare_env,
    rest::{
        create_author, create_ebook, create_format, create_genre, create_language, create_series,
        upload_ebook_with_source,
    },
    user_token,
};
use mbs4_server::config::ServerConfig;
use reqwest::{Client, RequestBuilder, StatusCode, Url};
use serde_json::{Value, json};
use tracing_test::traced_test;

const HOLMES: &str = "../../test-data/samples/Holmes.epub";
const HOUR: Duration = Duration::from_secs(3600);

struct Env {
    /// Logged in as admin
    client: Client,
    state: AppState,
    base_url: Url,
    mcp_token: String,
    guard: ConfigGuard,
}

impl Env {
    async fn new(test_name: &str) -> Self {
        Self::with_config(test_name, |_| {}).await
    }

    async fn with_config(test_name: &str, configure: impl FnOnce(&mut ServerConfig)) -> Self {
        let (mut args, mut guard) = prepare_env(test_name).await.unwrap();
        configure(&mut args);
        let base_url = args.base_url.clone();
        // Token created before the first start of the server must work
        let mcp_token = McpTokenManager::from_data_dir(guard.path())
            .unwrap()
            .issue("test", HOUR)
            .unwrap();
        let (client, state) = launch_env(args, TestUser::Admin, &mut guard).await.unwrap();
        Self {
            client,
            state,
            base_url,
            mcp_token,
            guard,
        }
    }

    fn url(&self, path: &str) -> Url {
        self.base_url.join(path).unwrap()
    }

    /// Request without any authentication
    fn mcp_request(&self, method: &str, params: Value) -> RequestBuilder {
        Client::new()
            .post(self.url("mcp"))
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
    }

    fn list_tools(&self) -> RequestBuilder {
        self.mcp_request("tools/list", json!({}))
    }

    async fn mcp(&self, method: &str, params: Value) -> Value {
        let response = self
            .mcp_request(method, params)
            .bearer_auth(&self.mcp_token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "application/json");
        let body: Value = response.json().await.unwrap();
        assert!(body["error"].is_null(), "{body}");
        body["result"].clone()
    }

    async fn call(&self, tool: &str, arguments: Value) -> Value {
        let result = self
            .mcp("tools/call", json!({"name": tool, "arguments": arguments}))
            .await;
        assert_ne!(result["isError"], true, "{result}");
        result["structuredContent"].clone()
    }

    async fn call_error(&self, tool: &str, arguments: Value) -> String {
        let result = self
            .mcp("tools/call", json!({"name": tool, "arguments": arguments}))
            .await;
        assert_eq!(result["isError"], true, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    }

    async fn upload_bytes(&self, file_name: &str, content: &[u8]) -> i64 {
        let path = self.guard.path().join(file_name);
        std::fs::write(&path, content).unwrap();
        self.upload(path.to_str().unwrap(), file_name).await
    }

    async fn upload(&self, path: &str, file_name: &str) -> i64 {
        let (client, url) = (&self.client, &self.base_url);
        let extension = file_name.rsplit('.').next().unwrap();
        create_format(client, url, extension, "application/test", extension)
            .await
            .unwrap();
        let language = create_language(client, url, extension, &extension[..2])
            .await
            .unwrap();
        upload_ebook_with_source(client, url, path, file_name, file_name, &[], language.id)
            .await
            .0
            .id
    }

    async fn text(&self, ebook_id: i64) -> String {
        let texts = self.state.texts();
        texts.with_text(ebook_id, str::to_string).await.unwrap()
    }

    async fn search_ids(&self, query: &str) -> Vec<i64> {
        let result = self.call("search_ebooks", json!({"query": query})).await;
        let ebooks = result["ebooks"].as_array().unwrap();
        ebooks.iter().map(|e| e["id"].as_i64().unwrap()).collect()
    }

    async fn wait_until_indexed(&self, query: &str, count: usize) {
        for _ in 0..100 {
            if self.search_ids(query).await.len() == count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{count} ebooks not found for {query}");
    }
}

async fn status(request: RequestBuilder) -> StatusCode {
    request.send().await.unwrap().status()
}

#[tokio::test]
#[traced_test]
async fn test_mcp_accepts_only_mcp_token_in_header() {
    let env = Env::new("test_mcp_accepts_only_mcp_token_in_header").await;

    let response = env.list_tools().send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");

    let login_token = user_token(&env.state).unwrap();
    for request in [
        env.list_tools().bearer_auth(&login_token),
        env.list_tools()
            .header("Cookie", format!("mbs4_token={login_token}")),
        env.list_tools()
            .header("Cookie", format!("mbs4_token={}", env.mcp_token)),
        env.list_tools().bearer_auth("mbs4_mcp_garbage"),
    ] {
        assert_eq!(status(request).await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        status(env.list_tools().bearer_auth(&env.mcp_token)).await,
        StatusCode::OK
    );
}

#[tokio::test]
#[traced_test]
async fn test_rest_api_refuses_mcp_token() {
    let env = Env::new("test_rest_api_refuses_mcp_token").await;
    for path in ["api/ebook", "search?query=holmes", "users"] {
        let request = Client::new().get(env.url(path)).bearer_auth(&env.mcp_token);
        assert_eq!(status(request).await, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
#[traced_test]
async fn test_mcp_client_ip_limits() {
    let env = Env::with_config("test_mcp_client_ip_limits", |args| {
        args.mcp_allowed_ips = "192.168.1.0/24".parse().unwrap();
        args.mcp_trusted_proxies = "127.0.0.1".parse().unwrap();
    })
    .await;
    let request = |forwarded: &str| {
        env.list_tools()
            .bearer_auth(&env.mcp_token)
            .header("X-Forwarded-For", forwarded)
    };
    assert_eq!(status(request("192.168.1.5")).await, StatusCode::OK);
    assert_eq!(
        status(request("192.168.1.5, 8.8.8.8")).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(env.list_tools().bearer_auth(&env.mcp_token)).await,
        StatusCode::FORBIDDEN
    );
    // Rest of the server is not limited
    let health = Client::new().get(env.url("health"));
    assert_eq!(status(health).await, StatusCode::OK);
}

#[tokio::test]
#[traced_test]
async fn test_mcp_forwarded_header_needs_configured_proxy() {
    for (index, proxies) in [None, Some("192.168.0.0/16")].into_iter().enumerate() {
        let name = format!("test_mcp_forwarded_header_needs_configured_proxy_{index}");
        let env = Env::with_config(&name, |args| {
            args.mcp_allowed_ips = "192.168.1.0/24".parse().unwrap();
            if let Some(proxies) = proxies {
                args.mcp_trusted_proxies = proxies.parse().unwrap();
            }
        })
        .await;
        let request = env
            .list_tools()
            .bearer_auth(&env.mcp_token)
            .header("X-Forwarded-For", "192.168.1.5");
        assert_eq!(status(request).await, StatusCode::FORBIDDEN, "{proxies:?}");
    }
}

#[tokio::test]
#[traced_test]
async fn test_mcp_accepts_public_host_name() {
    let env = Env::new("test_mcp_accepts_public_host_name").await;
    let request = env
        .list_tools()
        .bearer_auth(&env.mcp_token)
        .header("Host", "books.example.com");
    assert_eq!(status(request).await, StatusCode::OK);
}

#[tokio::test]
#[traced_test]
async fn test_mcp_oauth_discovery_is_not_answered_by_static_files() {
    let static_dir = tempfile::tempdir().unwrap();
    std::fs::write(static_dir.path().join("index.html"), "app").unwrap();
    let env = Env::with_config(
        "test_mcp_oauth_discovery_is_not_answered_by_static_files",
        |args| args.static_dir = Some(static_dir.path().to_path_buf()),
    )
    .await;
    let get = |path: &str| Client::new().get(env.url(path));
    assert_eq!(status(get("some/page")).await, StatusCode::OK);
    assert_eq!(
        status(get("mcp/.well-known/openid-configuration")).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
#[traced_test]
async fn test_mcp_initialize_and_list_tools() {
    let env = Env::new("test_mcp_initialize_and_list_tools").await;
    let info = env
        .mcp(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1.0"}
            }),
        )
        .await;
    assert_eq!(info["protocolVersion"], "2025-06-18");
    assert_eq!(info["serverInfo"]["name"], "mbs4");
    assert!(
        info["instructions"]
            .as_str()
            .unwrap()
            .contains("search_ebooks")
    );

    let result = env.mcp("tools/list", json!({})).await;
    let tools = result["tools"].as_array().unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "find_in_ebook",
            "get_ebook",
            "get_ebook_download_link",
            "read_ebook_text",
            "search_ebooks"
        ]
    );
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert!(!tool["description"].as_str().unwrap().is_empty());
    }
}

#[tokio::test]
#[traced_test]
async fn test_mcp_search_and_ebook_detail() {
    let env = Env::new("test_mcp_search_and_ebook_detail").await;
    let (client, url) = (&env.client, &env.base_url);
    let language = create_language(client, url, "Czech", "cs").await.unwrap();
    let genre = create_genre(client, url, "Sci-fi").await.unwrap();
    let series = create_series(client, url, "Nadace").await.unwrap();
    let author = create_author(client, url, "Asimov", Some("Isaac"))
        .await
        .unwrap();
    let mut ids = Vec::new();
    for (index, title) in ["Nadace", "Druhá Nadace"].iter().enumerate() {
        let ebook = json!({
            "title": title,
            "description": "O psychohistorii",
            "series_id": series.id,
            "series_index": index + 1,
            "language_id": language.id,
            "authors": [author.id],
            "genres": [genre.id],
        });
        ids.push(create_ebook(client, url, &ebook).await.unwrap().id);
    }
    env.wait_until_indexed("nadac* asimov", 2).await;

    assert_eq!(env.search_ids("druha nadace").await, [ids[1]]);
    assert_eq!(env.search_ids("DRUHA + asimov").await, [ids[1]]);
    // Uppercase operators would fail in the search index
    assert!(env.search_ids("nadace AND").await.is_empty());
    assert!(env.search_ids("vesmirne proudy").await.is_empty());
    let limited = json!({"query": "asimov", "limit": 1});
    let result = env.call("search_ebooks", limited).await;
    assert_eq!(result["ebooks"].as_array().unwrap().len(), 1);
    let error = env
        .call_error("search_ebooks", json!({"query": "a".repeat(256)}))
        .await;
    assert!(error.contains("255"));

    let result = env.call("search_ebooks", json!({"query": "druha"})).await;
    let summary = json!({
        "id": ids[1],
        "title": "Druhá Nadace",
        "authors": ["Isaac Asimov"],
        "series": "Nadace",
        "series_index": 2,
        "language": "Czech",
    });
    assert_eq!(result, json!({"ebooks": [summary]}));

    let mut detail = summary;
    detail["description"] = json!("O psychohistorii");
    detail["genres"] = json!(["Sci-fi"]);
    detail["sources"] = json!([]);
    detail["text_available"] = json!(false);
    let result = env.call("get_ebook", json!({"ebook_id": ids[1]})).await;
    assert_eq!(result, detail);

    let error = env
        .call_error("get_ebook", json!({"ebook_id": 999_999}))
        .await;
    assert_eq!(error, "Ebook not found");
}

#[tokio::test]
#[traced_test]
async fn test_mcp_ebook_sources() {
    let env = Env::new("test_mcp_ebook_sources").await;
    let (client, url) = (&env.client, &env.base_url);
    let language = create_language(client, url, "English", "en").await.unwrap();
    for (name, mime_type, extension) in [
        ("EPUB", "application/epub+zip", "epub"),
        ("DjVu", "image/vnd.djvu", "djvu"),
    ] {
        create_format(client, url, name, mime_type, extension)
            .await
            .unwrap();
    }
    let djvu = env.guard.path().join("scan.djvu");
    std::fs::write(&djvu, b"scanned pages").unwrap();

    for (path, name, format, text_available) in [
        (HOLMES, "Holmes.epub", "EPUB", true),
        (djvu.to_str().unwrap(), "scan.djvu", "DjVu", false),
    ] {
        let (ebook, source) =
            upload_ebook_with_source(client, url, path, name, name, &[], language.id).await;
        let result = env.call("get_ebook", json!({"ebook_id": ebook.id})).await;
        assert_eq!(result["text_available"], text_available);
        let sources = result["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0]["id"], source.id);
        assert_eq!(sources[0]["format"], format);
        assert_eq!(sources[0]["size"], source.size);
    }
}

#[tokio::test]
#[traced_test]
async fn test_mcp_read_whole_ebook() {
    let env = Env::new("test_mcp_read_whole_ebook").await;
    let id = env.upload(HOLMES, "Holmes.epub").await;
    let expected = env.text(id).await;

    let first = env.call("read_ebook_text", json!({"ebook_id": id})).await;
    let total_chars = first["total_chars"].as_u64().unwrap() as usize;
    assert_eq!(total_chars, expected.chars().count());
    let outline = first["outline"].as_array().unwrap().clone();
    let heading = outline
        .iter()
        .find(|h| h["title"] == "The Adventures of Sherlock Holmes")
        .unwrap();
    assert_eq!(heading["level"], 1);
    let page = env
        .call(
            "read_ebook_text",
            json!({"ebook_id": id, "offset": heading["offset"], "length": 100}),
        )
        .await;
    assert!(
        page["text"]
            .as_str()
            .unwrap()
            .starts_with("# The Adventures of Sherlock Holmes")
    );
    assert!(page["outline"].is_null());

    let mut text = String::new();
    let mut page = first;
    loop {
        let page_text = page["text"].as_str().unwrap();
        assert!(page_text.chars().count() <= 50_000);
        text.push_str(page_text);
        let Some(offset) = page["next_offset"].as_u64() else {
            break;
        };
        page = env
            .call(
                "read_ebook_text",
                json!({"ebook_id": id, "offset": offset, "length": 1_000_000}),
            )
            .await;
    }
    assert_eq!(text, expected);

    let error = env
        .call_error(
            "read_ebook_text",
            json!({"ebook_id": id, "offset": total_chars}),
        )
        .await;
    assert!(error.contains(&total_chars.to_string()));

    let conversions: Value = env
        .client
        .get(env.url(&format!("api/ebook/{id}/conversion")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conversions, json!([]));
}

#[tokio::test]
#[traced_test]
async fn test_mcp_find_in_ebook() {
    let env = Env::new("test_mcp_find_in_ebook").await;
    let id = env.upload(HOLMES, "Holmes.epub").await;

    let phrase = "to sherlock holmes she is always the woman";
    let result = env
        .call("find_in_ebook", json!({"ebook_id": id, "phrase": phrase}))
        .await;
    assert_eq!(result["total_matches"], 1);
    let passage = &result["passages"][0];
    assert!(
        passage["text"]
            .as_str()
            .unwrap()
            .contains("I have seldom heard him")
    );
    let page = env
        .call(
            "read_ebook_text",
            json!({"ebook_id": id, "offset": passage["offset"]}),
        )
        .await;
    assert!(
        page["text"]
            .as_str()
            .unwrap()
            .starts_with("To Sherlock Holmes she is always")
    );

    let result = env
        .call(
            "find_in_ebook",
            json!({"ebook_id": id, "phrase": "Watson", "limit": 2}),
        )
        .await;
    assert!(result["total_matches"].as_u64().unwrap() > 50);
    assert_eq!(result["passages"].as_array().unwrap().len(), 2);

    let result = env
        .call("find_in_ebook", json!({"ebook_id": id, "phrase": "Poirot"}))
        .await;
    assert_eq!(result, json!({"total_matches": 0, "passages": []}));
    let error = env
        .call_error("find_in_ebook", json!({"ebook_id": id, "phrase": " "}))
        .await;
    assert_eq!(error, "Phrase is empty");
}

#[tokio::test]
#[traced_test]
async fn test_mcp_ebooks_without_text() {
    let env = Env::new("test_mcp_ebooks_without_text").await;
    let scan = env.upload_bytes("scan.djvu", b"scanned pages").await;
    let corrupt = env.upload_bytes("corrupt.epub", b"not an epub").await;
    for (id, expected) in [
        (scan, "No text can be extracted from this ebook"),
        (corrupt, "Extraction of text from this ebook failed"),
        (999_999, "Ebook not found"),
    ] {
        let read = json!({"ebook_id": id});
        assert_eq!(env.call_error("read_ebook_text", read).await, expected);
        let find = json!({"ebook_id": id, "phrase": "page"});
        assert_eq!(env.call_error("find_in_ebook", find).await, expected);
        let link = json!({"ebook_id": id, "kind": "text"});
        assert_eq!(
            env.call_error("get_ebook_download_link", link).await,
            expected
        );
    }
}

/// Follows a link without any authentication
async fn download(link: &Value) -> Vec<u8> {
    let response = reqwest::get(link["url"].as_str().unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-disposition"],
        format!(
            "attachment; filename=\"{}\"",
            link["file_name"].as_str().unwrap()
        )
    );
    let content = response.bytes().await.unwrap().to_vec();
    assert_eq!(link["size"], content.len());
    content
}

#[tokio::test]
#[traced_test]
async fn test_mcp_download_text_and_original() {
    let env = Env::new("test_mcp_download_text_and_original").await;
    let id = env.upload(HOLMES, "Holmes.epub").await;
    let get_link = async |arguments| env.call("get_ebook_download_link", arguments).await;

    let link = get_link(json!({"ebook_id": id})).await;
    assert!(
        link["url"]
            .as_str()
            .unwrap()
            .starts_with(env.url("mcp-download/").as_str())
    );
    assert!(link["file_name"].as_str().unwrap().ends_with(".md"));
    let text = env.text(id).await;
    assert_eq!(download(&link).await, text.as_bytes());

    let link = get_link(json!({"ebook_id": id, "kind": "original"})).await;
    assert!(link["file_name"].as_str().unwrap().ends_with(".epub"));
    assert_eq!(download(&link).await, std::fs::read(HOLMES).unwrap());

    let scan = env.upload_bytes("scan.djvu", b"scanned pages").await;
    let link = get_link(json!({"ebook_id": scan, "kind": "original"})).await;
    assert_eq!(download(&link).await, b"scanned pages");

    let detail = env.call("get_ebook", json!({"ebook_id": scan})).await;
    let source_id = &detail["sources"][0]["id"];
    let chosen = json!({"ebook_id": scan, "kind": "original", "source_id": source_id});
    assert_eq!(download(&get_link(chosen).await).await, b"scanned pages");
    for (arguments, expected) in [
        (
            json!({"ebook_id": id, "kind": "original", "source_id": source_id}),
            "Ebook has no source with this id",
        ),
        (
            json!({"ebook_id": scan, "source_id": source_id}),
            "source_id can be used only with kind original",
        ),
        (
            json!({"ebook_id": 999_999, "kind": "original"}),
            "Ebook not found",
        ),
    ] {
        let error = env.call_error("get_ebook_download_link", arguments).await;
        assert_eq!(error, expected);
    }

    let deleted = env
        .client
        .delete(env.url(&format!("api/ebook/{scan}")))
        .send()
        .await
        .unwrap();
    assert!(deleted.status().is_success());
    let request = Client::new().get(link["url"].as_str().unwrap());
    assert_eq!(status(request).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[traced_test]
async fn test_mcp_download_link_ends_with_source_change() {
    let env = Env::new("test_mcp_download_link_ends_with_source_change").await;
    let id = env.upload_bytes("old.txt", b"old notes").await;
    let get_link = async |kind: &str| {
        let arguments = json!({"ebook_id": id, "kind": kind});
        env.call("get_ebook_download_link", arguments).await
    };
    let old_links = [get_link("text").await, get_link("original").await];
    for link in &old_links {
        assert_eq!(download(link).await, b"old notes");
    }

    // The file is replaced, everything else including the hash stays the same
    let detail = env.call("get_ebook", json!({"ebook_id": id})).await;
    let source_url = env.url(&format!("api/source/{}", detail["sources"][0]["id"]));
    let response = env.client.get(source_url.clone()).send().await.unwrap();
    let mut source: Value = response.json().await.unwrap();
    source["location"] = json!("č.txt");
    let books = env.guard.path().join("ebooks/books");
    std::fs::write(books.join("č.txt"), b"new notes").unwrap();
    let request = env.client.put(source_url).json(&source);
    assert!(status(request).await.is_success());

    let assert_old_links_do_not_work = async || {
        for link in &old_links {
            let request = Client::new().get(link["url"].as_str().unwrap());
            assert_eq!(status(request).await, StatusCode::NOT_FOUND);
        }
    };
    assert_old_links_do_not_work().await;
    assert_eq!(env.text(id).await, "new notes");
    assert_old_links_do_not_work().await;
    for (kind, file_name, disposition) in [
        (
            "text",
            "č.md",
            "filename=\"_.md\"; filename*=UTF-8''%C4%8D.md",
        ),
        (
            "original",
            "č.txt",
            "filename=\"_.txt\"; filename*=UTF-8''%C4%8D.txt",
        ),
    ] {
        let link = get_link(kind).await;
        assert_eq!(link["file_name"], file_name);
        let response = reqwest::get(link["url"].as_str().unwrap()).await.unwrap();
        assert_eq!(
            response.headers()["content-disposition"],
            format!("attachment; {disposition}")
        );
        assert_eq!(response.bytes().await.unwrap(), "new notes");
    }
}

#[tokio::test]
#[traced_test]
async fn test_mcp_download_refuses_other_tokens() {
    let env = Env::new("test_mcp_download_refuses_other_tokens").await;
    let id = env.upload_bytes("notes.txt", b"some notes").await;
    let link = env
        .call("get_ebook_download_link", json!({"ebook_id": id}))
        .await;
    assert_eq!(download(&link).await, b"some notes");

    let url = link["url"].as_str().unwrap();
    let token = url.rsplit('/').next().unwrap();
    let (header, rest) = token.split_once('.').unwrap();
    let (_, signature) = rest.split_once('.').unwrap();
    let other_link = McpTokenManager::new(&[7; 64])
        .issue_download(1, 1, DownloadKind::Original)
        .unwrap();
    let other_claim = other_link.split('.').nth(1).unwrap();
    let mcp_jwt = env.mcp_token.strip_prefix("mbs4_mcp_").unwrap();
    for token in [
        "garbage",
        &other_link,
        &format!("{header}.{other_claim}.{signature}"),
        &env.mcp_token,
        mcp_jwt,
        &user_token(&env.state).unwrap(),
    ] {
        let request = env.client.get(env.url(&format!("mcp-download/{token}")));
        assert_eq!(status(request).await, StatusCode::FORBIDDEN, "{token}");
    }
    let request = env.list_tools().bearer_auth(token);
    assert_eq!(status(request).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[traced_test]
async fn test_mcp_download_client_ip_limits() {
    let env = Env::with_config("test_mcp_download_client_ip_limits", |args| {
        args.mcp_allowed_ips = "192.168.1.0/24".parse().unwrap();
        args.mcp_trusted_proxies = "127.0.0.1".parse().unwrap();
    })
    .await;
    // Unknown source, so only an allowed client gets to 404
    let token = McpTokenManager::from_data_dir(env.guard.path())
        .unwrap()
        .issue_download(999_999, 1, DownloadKind::Text)
        .unwrap();
    let request = || Client::new().get(env.url(&format!("mcp-download/{token}")));
    let allowed = request().header("X-Forwarded-For", "192.168.1.5");
    assert_eq!(status(allowed).await, StatusCode::NOT_FOUND);
    let refused = request().header("X-Forwarded-For", "8.8.8.8");
    assert_eq!(status(refused).await, StatusCode::FORBIDDEN);
}
