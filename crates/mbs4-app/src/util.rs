use std::{future::Future, io::ErrorKind};

use mbs4_store::{error::StoreError, file_store::FileStore, text_path, Store, ValidPath};
use tracing::error;

pub async fn cleanup_file_on_error<T, E, Fut>(
    store: &FileStore,
    stored_path: ValidPath,
    operation: Fut,
) -> Result<T, E>
where
    Fut: Future<Output = Result<T, E>>,
{
    match operation.await {
        Ok(value) => Ok(value),
        Err(err) => {
            store
                .delete(&stored_path)
                .await
                .inspect_err(|delete_err| {
                    error!(
                        "Failed to clean up stored file after downstream error at {:?}: {}",
                        stored_path, delete_err
                    )
                })
                .ok();
            Err(err)
        }
    }
}

pub async fn delete_cached_text(store: &FileStore, source_id: i64) {
    match store.delete(&text_path(source_id)).await {
        Ok(()) | Err(StoreError::NotFound(_)) => {}
        Err(StoreError::IoError(e)) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => error!("Failed to delete cached text of source {source_id}: {e}"),
    }
}
