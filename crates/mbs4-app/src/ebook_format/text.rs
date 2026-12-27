use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::{
    future::{BoxFuture, Shared},
    FutureExt as _,
};
use mbs4_dal::{
    ebook::EbookRepository,
    source::{EbookSource, SourceRepository},
};
use mbs4_store::{
    delete_cached_text, file_store::FileStore, text_path, Store as _, StorePrefix, ValidPath,
};
use tokio::{fs, sync::Semaphore, task::spawn_blocking};
use tracing::error;

use crate::ebook_format::{convertor::Convertor, source_pick::pick_best_source};

const EXTRACTION_WAIT: Duration = Duration::from_secs(45);
/// Limits memory, a text is several MB in extreme cases.
const MAX_LOADED_TEXTS: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum TextError {
    #[error("Ebook has no source with extractable text")]
    NoText,
    #[error("Text of the ebook is still being prepared")]
    InProgress,
    #[error("Text extraction failed")]
    Failed,
    #[error(transparent)]
    Database(#[from] mbs4_dal::Error),
}

#[derive(Debug, Clone, Copy)]
enum ExtractionFailure {
    NoText,
    Failed,
}

impl From<ExtractionFailure> for TextError {
    fn from(failure: ExtractionFailure) -> Self {
        match failure {
            ExtractionFailure::NoText => TextError::NoText,
            ExtractionFailure::Failed => TextError::Failed,
        }
    }
}

#[derive(Debug)]
pub struct CachedText {
    pub source_id: i64,
    pub path: PathBuf,
}

type Extraction = Shared<BoxFuture<'static, Result<(), ExtractionFailure>>>;

/// Extracts text of ebooks and caches it in the store.
#[derive(Clone)]
pub struct TextExtractor {
    pool: mbs4_dal::Pool,
    store: FileStore,
    convertor: Convertor,
    running: Arc<Mutex<HashMap<i64, Extraction>>>,
    loaded: Arc<Semaphore>,
    wait: Duration,
}

impl TextExtractor {
    pub fn new(pool: mbs4_dal::Pool, store: FileStore, convertor: Convertor) -> Self {
        Self {
            pool,
            store,
            convertor,
            running: Default::default(),
            loaded: Arc::new(Semaphore::new(MAX_LOADED_TEXTS)),
            wait: EXTRACTION_WAIT,
        }
    }

    /// Changes how long callers wait before [`TextError::InProgress`].
    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    /// Loads text of the ebook and calls `f` with it in a blocking thread.
    pub async fn with_text<T: Send + 'static>(
        &self,
        ebook_id: i64,
        f: impl FnOnce(&str) -> T + Send + 'static,
    ) -> Result<T, TextError> {
        let cached = self.cached_text(ebook_id).await?;
        let permit = self.loaded.clone().acquire_owned().await;
        spawn_blocking(move || {
            // Held here, as the thread continues even if the request is gone
            let _permit = permit;
            std::fs::read_to_string(&cached.path).map(|text| f(&text))
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result.map_err(Into::into))
        .map_err(|e| {
            error!("Failed to use text of ebook {ebook_id}: {e}");
            TextError::Failed
        })
    }

    pub async fn cached_text(&self, ebook_id: i64) -> Result<CachedText, TextError> {
        EbookRepository::new(self.pool.clone())
            .get(ebook_id)
            .await?;
        let sources = SourceRepository::new(self.pool.clone())
            .list_for_ebook(ebook_id)
            .await?;
        let source = pick_best_source(&sources).ok_or(TextError::NoText)?;

        let extraction = self.extraction(source);
        tokio::time::timeout(self.wait, extraction)
            .await
            .map_err(|_| TextError::InProgress)??;

        Ok(CachedText {
            source_id: source.id,
            path: self.local_path(&text_path(source.id)),
        })
    }

    /// Joins the running extraction of the source or starts a new one. It runs
    /// in its own task, so it finishes even if all waiting requests are gone.
    fn extraction(&self, source: &EbookSource) -> Extraction {
        let mut running = self.running.lock().unwrap();
        if let Some(extraction) = running.get(&source.id) {
            return extraction.clone();
        }
        let task = tokio::spawn({
            let this = self.clone();
            let source = source.clone();
            async move {
                let _guard = RunningGuard {
                    running: this.running.clone(),
                    source_id: source.id,
                };
                this.extract(&source).await
            }
        });
        let extraction = async move {
            task.await.unwrap_or_else(|e| {
                error!("Text extraction task failed: {e}");
                Err(ExtractionFailure::Failed)
            })
        }
        .boxed()
        .shared();
        running.insert(source.id, extraction.clone());
        extraction
    }

    async fn extract(&self, source: &EbookSource) -> Result<(), ExtractionFailure> {
        let result: anyhow::Result<bool> = async {
            let cached = text_path(source.id);
            if fs::try_exists(self.local_path(&cached)).await? {
                return Ok(true);
            }
            let sources = SourceRepository::new(self.pool.clone());
            let before = sources.get(source.id).await?;
            let path = ValidPath::new(before.location.clone())?.with_prefix(StorePrefix::Books);
            let text = self.source_text(&self.local_path(&path)).await?;
            if text.trim().is_empty() {
                return Ok(false);
            }
            self.store
                .store_data_overwrite(&cached, text.as_bytes())
                .await?;
            // counterpart of the rule in `delete_cached_text`
            let unchanged = sources
                .get(source.id)
                .await
                .is_ok_and(|now| now.location == before.location && now.hash == before.hash);
            if !unchanged {
                delete_cached_text(&self.store, source.id).await;
                anyhow::bail!("source was changed or deleted during extraction");
            }
            Ok(true)
        }
        .await;

        match result {
            Ok(true) => Ok(()),
            Ok(false) => Err(ExtractionFailure::NoText),
            Err(e) => {
                error!("Failed to extract text of source {}: {e}", source.id);
                Err(ExtractionFailure::Failed)
            }
        }
    }

    async fn source_text(&self, path: &Path) -> anyhow::Result<String> {
        let is_txt = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"));
        if is_txt {
            return Ok(decode_text(&fs::read(path).await?));
        }
        let converted = self.convertor.convert_to_text(path).await?;
        let text = fs::read(&converted).await;
        fs::remove_file(&converted)
            .await
            .inspect_err(|e| error!("Failed to delete temporary file {converted:?}: {e}"))
            .ok();
        Ok(String::from_utf8_lossy(&text?).into_owned())
    }

    fn local_path(&self, path: &ValidPath) -> PathBuf {
        self.store
            .local_path(path)
            .expect("Current implementation always provides path")
    }
}

struct RunningGuard {
    running: Arc<Mutex<HashMap<i64, Extraction>>>,
    source_id: i64,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.running.lock().unwrap().remove(&self.source_id);
    }
}

/// Text files have no declared encoding: anything that is not Unicode is
/// assumed to be windows-1250, as in the Calibre conversions.
fn decode_text(bytes: &[u8]) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.trim_start_matches('\u{feff}').into(),
        // also detects UTF-16 by its byte order mark
        Err(_) => encoding_rs::WINDOWS_1250.decode(bytes).0,
    };
    text.replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_text_utf8() {
        assert_eq!(decode_text("Válka s mloky".as_bytes()), "Válka s mloky");
        assert_eq!(decode_text("\u{feff}Válka".as_bytes()), "Válka");
    }

    #[test]
    fn test_decode_text_windows_1250() {
        assert_eq!(
            decode_text(b"P\xf8\xedli\x9a \x9elu\x9dou\xe8k\xfd k\xf9\xf2"),
            "Příliš žluťoučký kůň"
        );
    }

    #[test]
    fn test_decode_text_utf16_with_bom() {
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend("Čapek".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_text(&bytes), "Čapek");
    }

    #[test]
    fn test_decode_text_normalizes_line_ends() {
        assert_eq!(decode_text(b"one\r\ntwo\nthree"), "one\ntwo\nthree");
    }
}
