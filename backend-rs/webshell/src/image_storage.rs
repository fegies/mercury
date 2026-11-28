use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use tokio::io::AsyncRead;
use uuid::Uuid;

use crate::error::WebshellError;

// Storage failures are server faults (an unhandled IOException in C# falls
// through to a 500), so they surface as WebshellError::Internal rather than
// one of the client-facing statuses.
#[async_trait]
pub trait ImageStorage: Send + Sync {
    // A `dyn` reader keeps the trait object safe (an `impl` bound would make
    // `store` generic and break `Arc<dyn ImageStorage>` callers like the Entra
    // provisioner).
    async fn store(
        &self,
        area: &str,
        source: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<Uuid, WebshellError>;

    fn resolve_path(&self, area: &str, id: Uuid) -> Option<PathBuf>;

    async fn delete(&self, area: &str, id: Uuid);
}

pub struct FsImageStorage {
    base_path: PathBuf,
}

impl FsImageStorage {
    pub fn new(base_path: impl Into<PathBuf>) -> Self {
        Self {
            base_path: normalize(base_path.into().as_path()),
        }
    }

    fn file_path(&self, area: &str, id: Uuid) -> PathBuf {
        self.base_path.join(area).join(format!("{id}.bin"))
    }
}

#[async_trait]
impl ImageStorage for FsImageStorage {
    async fn store(
        &self,
        area: &str,
        source: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<Uuid, WebshellError> {
        let id = Uuid::new_v4();
        let path = self.file_path(area, id);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut file = tokio::fs::File::create(&path).await?;
        tokio::io::copy(source, &mut file).await?;
        Ok(id)
    }

    fn resolve_path(&self, area: &str, id: Uuid) -> Option<PathBuf> {
        let path = self.file_path(area, id);
        path.is_file().then_some(path)
    }

    async fn delete(&self, area: &str, id: Uuid) {
        // Best-effort like the C# service: delete errors are swallowed and
        // missing files are not an error, which keeps rollback idempotent.
        let _ = tokio::fs::remove_file(self.file_path(area, id)).await;
    }
}

// Path.GetFullPath equivalent: relative paths join the current directory, then
// `.` and `..` components collapse lexically (without touching the disk).
fn normalize(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|current| current.join(path))
            .unwrap_or(path.to_path_buf())
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // Popping past the root leaves the root, like GetFullPath.
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir() -> PathBuf {
        let unique = format!(
            "webshell-image-storage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock should not go backwards")
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).expect("temp dir should be creatable");
        dir
    }

    #[test]
    fn normalizes_base_path_like_get_full_path() {
        let storage = FsImageStorage::new("/tmp/base/../images/./storage");
        assert_eq!(storage.base_path, PathBuf::from("/tmp/images/storage"));
    }

    #[test]
    fn resolves_relative_base_paths_against_the_current_directory() {
        let storage = FsImageStorage::new("var/images");
        assert_eq!(
            storage.base_path,
            std::env::current_dir()
                .expect("current dir should be readable")
                .join("var/images")
        );
    }

    #[tokio::test]
    async fn stores_resolves_and_deletes_blobs() {
        let base = unique_temp_dir();
        let storage = FsImageStorage::new(base.clone());
        let mut source = std::io::Cursor::new(b"blob-bytes".to_vec());
        let id = storage.store("users", &mut source).await.unwrap();

        let path = storage.resolve_path("users", id).unwrap();
        assert!(path.starts_with(&base));
        assert_eq!(path.extension().unwrap(), "bin");
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"blob-bytes");

        assert_eq!(storage.resolve_path("auctions", id), None);

        storage.delete("users", id).await;
        assert_eq!(storage.resolve_path("users", id), None);

        storage.delete("users", id).await;
        storage.delete("users", Uuid::nil()).await;

        tokio::fs::remove_dir_all(&base).await.unwrap();
    }

    #[tokio::test]
    async fn store_surfaces_io_failures_as_internal_errors() {
        let base = unique_temp_dir();
        std::fs::write(base.join("occupied"), b"").unwrap();
        let storage = FsImageStorage::new(base.join("occupied"));
        let mut source = std::io::Cursor::new(b"blob-bytes".to_vec());

        let error = storage.store("users", &mut source).await.unwrap_err();
        assert!(matches!(error, WebshellError::Internal(_)));

        tokio::fs::remove_dir_all(&base).await.unwrap();
    }
}
