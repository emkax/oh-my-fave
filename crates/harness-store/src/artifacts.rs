use std::fs;
use std::path::PathBuf;

use harness_core::{
    ArtifactId, ArtifactRef, ArtifactStore, BoxFuture, CURRENT_SCHEMA_VERSION, HarnessError,
    PutArtifactRequest, Result, SafePathPattern, Sha256Digest,
};
use uuid::Uuid;

use crate::sqlite::SqliteStore;

/// Content-addressed local artifact registry partitioned by project ID with SHA-256 verification.
#[derive(Debug, Clone)]
pub struct LocalArtifactStore {
    store: SqliteStore,
    root: PathBuf,
}

impl LocalArtifactStore {
    pub fn new(store: SqliteStore) -> Result<Self> {
        let root = store.state_root().join("projects");
        fs::create_dir_all(&root).map_err(|e| {
            HarnessError::Io(format!("create artifact root {}: {e}", root.display()))
        })?;
        Ok(Self { store, root })
    }

    fn blob_path(&self, project_id: &harness_core::ProjectId, sha: &Sha256Digest) -> PathBuf {
        self.root
            .join(project_id.as_str())
            .join("artifacts")
            .join(sha.as_str())
    }
}

impl ArtifactStore for LocalArtifactStore {
    fn put_bytes<'a>(&'a self, req: PutArtifactRequest<'a>) -> BoxFuture<'a, ArtifactRef> {
        Box::pin(async move {
            let rel = SafePathPattern::new(req.relative_path)?;
            let sha = Sha256Digest::from_bytes(req.bytes);
            let blob = self.blob_path(req.project_id, &sha);
            if let Some(parent) = blob.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    HarnessError::Io(format!("create artifact dir {}: {e}", parent.display()))
                })?;
            }
            if !blob.exists() {
                fs::write(&blob, req.bytes).map_err(|e| {
                    HarnessError::Io(format!("write artifact {}: {e}", blob.display()))
                })?;
            }

            let artifact = ArtifactRef {
                schema_version: CURRENT_SCHEMA_VERSION,
                id: ArtifactId::new(format!("art-{}", Uuid::new_v4().simple()))?,
                project_id: req.project_id.clone(),
                owner_role: req.owner_role,
                run_id: req.run_id.clone(),
                relative_path: rel,
                media_type: req.media_type.to_string(),
                sha256: sha,
                size_bytes: req.bytes.len() as u64,
                provenance: req.provenance.to_string(),
            };
            self.store.save_artifact_ref(&artifact)?;
            Ok(artifact)
        })
    }

    fn get_bytes<'a>(
        &'a self,
        project_id: &'a harness_core::ProjectId,
        artifact_id: &'a ArtifactId,
    ) -> BoxFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let meta = self.store.get_artifact_ref(project_id, artifact_id)?;
            let blob = self.blob_path(project_id, &meta.sha256);
            let bytes = fs::read(&blob)
                .map_err(|e| HarnessError::Io(format!("read artifact {}: {e}", blob.display())))?;
            let actual_sha = Sha256Digest::from_bytes(&bytes);
            if actual_sha != meta.sha256 {
                return Err(HarnessError::StateConflict(format!(
                    "artifact integrity check failed for {artifact_id}: expected {}, got {actual_sha}",
                    meta.sha256
                )));
            }
            Ok(bytes)
        })
    }
}
