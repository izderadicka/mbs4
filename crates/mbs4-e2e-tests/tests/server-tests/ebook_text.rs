use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use mbs4_app::{
    ebook_format::text::{TextError, TextExtractor},
    state::AppState,
};
use mbs4_dal::{
    ebook::Ebook,
    source::{Source, SourceRepository},
};
use mbs4_e2e_tests::{
    ConfigGuard, TestUser, launch_env, prepare_env,
    rest::{create_ebook, create_format, create_language, upload_ebook_with_source},
};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use tracing_test::traced_test;

const METRICS_TOKEN: &str = "test-metrics-token";
const HOLMES: &str = "../../test-data/samples/Holmes.epub";

struct Env {
    client: Client,
    state: AppState,
    base_url: Url,
    language_id: i64,
    guard: ConfigGuard,
}

impl Env {
    async fn new(test_name: &str) -> Self {
        let (mut args, mut guard) = prepare_env(test_name).await.unwrap();
        args.metrics_token = Some(METRICS_TOKEN.to_string());
        let base_url = args.base_url.clone();
        let (client, state) = launch_env(args, TestUser::Admin, &mut guard).await.unwrap();
        for (name, mime_type, extension) in [
            ("EPUB", "application/epub+zip", "epub"),
            ("Text", "text/plain", "txt"),
            ("DjVu", "image/vnd.djvu", "djvu"),
        ] {
            create_format(&client, &base_url, name, mime_type, extension)
                .await
                .unwrap();
        }
        let language_id = create_language(&client, &base_url, "Czech", "cs")
            .await
            .unwrap()
            .id;
        Self {
            client,
            state,
            base_url,
            language_id,
            guard,
        }
    }

    async fn upload(&self, file_path: &str, title: &str) -> (Ebook, Source) {
        let file_name = Path::new(file_path).file_name().unwrap().to_str().unwrap();
        upload_ebook_with_source(
            &self.client,
            &self.base_url,
            file_path,
            file_name,
            title,
            &[],
            self.language_id,
        )
        .await
    }

    async fn upload_bytes(&self, file_name: &str, content: &[u8]) -> (Ebook, Source) {
        let path = self.guard.path().join(file_name);
        tokio::fs::write(&path, content).await.unwrap();
        self.upload(path.to_str().unwrap(), file_name).await
    }

    fn texts(&self) -> &TextExtractor {
        self.state.texts()
    }

    async fn text(&self, ebook_id: i64) -> Result<String, TextError> {
        self.texts().with_text(ebook_id, str::to_string).await
    }

    fn cached_file(&self, source: &Source) -> std::path::PathBuf {
        self.guard
            .path()
            .join(format!("ebooks/texts/{}.md", source.id))
    }

    async fn get(&self, path: &str) -> Value {
        let response = self.client.get(self.base_url.join(path).unwrap());
        response.send().await.unwrap().json().await.unwrap()
    }

    async fn delete(&self, path: &str) {
        let response = self.client.delete(self.base_url.join(path).unwrap());
        assert!(response.send().await.unwrap().status().is_success());
    }

    #[cfg(feature = "observability")]
    async fn assert_extractions(&self, expected: u32) {
        let metrics = Client::new()
            .get(self.base_url.join("metrics").unwrap())
            .bearer_auth(METRICS_TOKEN)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let counts: Vec<&str> = metrics
            .lines()
            .filter(|l| l.contains("text_extract") && l.contains("_total{"))
            .filter_map(|l| l.rsplit(' ').next())
            .filter(|count| *count != "0")
            .collect();
        assert_eq!(counts, vec![expected.to_string()], "{metrics}");
    }

    #[cfg(not(feature = "observability"))]
    async fn assert_extractions(&self, _expected: u32) {}
}

#[tokio::test]
#[traced_test]
async fn test_text_is_extracted_once_and_cached() {
    let env = Env::new("test_text_cached").await;
    let (ebook, source) = env.upload(HOLMES, "Holmes").await;

    let (first, second) = tokio::join!(env.text(ebook.id), env.text(ebook.id));
    let (first, second) = (first.unwrap(), second.unwrap());
    assert!(first.contains("# The Adventures of Sherlock Holmes"));
    assert_eq!(first, second);
    assert!(env.cached_file(&source).exists());

    let cached = env.text(ebook.id).await.unwrap();
    assert_eq!(cached, first);
    env.assert_extractions(1).await;

    let conversions = env.get(&format!("api/ebook/{}/conversion", ebook.id)).await;
    assert_eq!(conversions, json!([]));
}

#[tokio::test]
#[traced_test]
async fn test_extraction_continues_after_caller_stops_waiting() {
    let env = Env::new("test_text_in_progress").await;
    let (ebook, _source) = env.upload(HOLMES, "Holmes").await;

    let impatient = env.texts().clone().with_wait(Duration::ZERO);
    let result = impatient.with_text(ebook.id, str::to_string).await;
    assert!(matches!(result, Err(TextError::InProgress)), "{result:?}");

    env.text(ebook.id).await.unwrap();
    env.assert_extractions(1).await;
}

#[tokio::test]
#[traced_test]
async fn test_number_of_loaded_texts_is_limited() {
    let env = Env::new("test_text_limit").await;
    let (ebook, _source) = env.upload_bytes("notes.txt", b"notes").await;
    let loaded = Arc::new(AtomicUsize::new(0));
    let requests = (0..12).map(|_| {
        let loaded = loaded.clone();
        env.texts().with_text(ebook.id, move |_| {
            let now = loaded.fetch_add(1, Ordering::SeqCst) + 1;
            std::thread::sleep(Duration::from_millis(50));
            loaded.fetch_sub(1, Ordering::SeqCst);
            now
        })
    });
    let counts = futures::future::try_join_all(requests).await.unwrap();
    assert_eq!(counts.into_iter().max(), Some(4));
}

#[tokio::test]
#[traced_test]
async fn test_cached_text_is_deleted_with_source_or_ebook() {
    let env = Env::new("test_text_deleted").await;

    let (ebook, source) = env.upload_bytes("first.txt", b"first").await;
    env.text(ebook.id).await.unwrap();
    assert!(env.cached_file(&source).exists());
    env.delete(&format!("api/ebook/{}", ebook.id)).await;
    assert!(!env.cached_file(&source).exists());

    let (ebook, source) = env.upload_bytes("second.txt", b"second").await;
    env.text(ebook.id).await.unwrap();
    assert!(env.cached_file(&source).exists());
    env.delete(&format!("api/source/{}", source.id)).await;
    assert!(!env.cached_file(&source).exists());
}

#[tokio::test]
#[traced_test]
async fn test_changed_source_gets_new_text() {
    let env = Env::new("test_text_source_changed").await;
    let (ebook, source) = env.upload_bytes("old.txt", b"old").await;
    let (_, other_source) = env.upload_bytes("new.txt", b"new").await;
    let text = env.text(ebook.id).await.unwrap();
    assert_eq!(text, "old");

    let mut payload = serde_json::to_value(&source).unwrap();
    payload["location"] = json!(other_source.location);
    payload["hash"] = json!(other_source.hash);
    let response = env
        .client
        .put(
            env.base_url
                .join(&format!("api/source/{}", source.id))
                .unwrap(),
        )
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());

    let text = env.text(ebook.id).await.unwrap();
    assert_eq!(text, "new");
}

#[tokio::test]
#[traced_test]
async fn test_source_deleted_during_extraction_leaves_no_text() {
    let env = Env::new("test_text_source_deleted").await;
    let (ebook, source) = env.upload(HOLMES, "Holmes").await;

    // only the row is deleted: the extraction still has its file and succeeds
    let (result, ()) = tokio::join!(env.text(ebook.id), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        SourceRepository::new(env.state.pool().clone())
            .delete(source.id)
            .await
            .unwrap();
    });

    assert!(!env.cached_file(&source).exists());
    assert!(matches!(result, Err(TextError::Failed)), "{result:?}");
    env.assert_extractions(1).await;
}

#[tokio::test]
#[traced_test]
async fn test_text_file_in_windows_1250() {
    let env = Env::new("test_text_encoding").await;
    let (ebook, _source) = env
        .upload_bytes(
            "kun.txt",
            b"P\xf8\xedli\x9a \x9elu\x9dou\xe8k\xfd k\xf9\xf2",
        )
        .await;
    let text = env.text(ebook.id).await.unwrap();
    assert_eq!(text, "Příliš žluťoučký kůň");
}

#[tokio::test]
#[traced_test]
async fn test_ebooks_without_text() {
    let env = Env::new("test_text_missing").await;

    let result = env.text(12345).await;
    assert!(
        matches!(
            result,
            Err(TextError::Database(mbs4_dal::Error::RecordNotFound(_)))
        ),
        "{result:?}"
    );

    let payload = json!({"title": "No source", "language_id": env.language_id});
    let no_source = create_ebook(&env.client, &env.base_url, &payload)
        .await
        .unwrap();
    let (djvu, _) = env.upload_bytes("scan.djvu", b"AT&TFORM").await;
    let (blank, blank_source) = env.upload_bytes("blank.txt", b" \r\n ").await;
    for ebook in [no_source, djvu, blank] {
        let result = env.text(ebook.id).await;
        assert!(
            matches!(result, Err(TextError::NoText)),
            "{}: {result:?}",
            ebook.title
        );
    }
    assert!(!env.cached_file(&blank_source).exists());

    let (corrupt, source) = env.upload_bytes("corrupt.epub", b"not an epub").await;
    let result = env.text(corrupt.id).await;
    assert!(matches!(result, Err(TextError::Failed)), "{result:?}");
    assert!(!env.cached_file(&source).exists());
}
