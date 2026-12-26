//! Hold the first successfully observed directory open for each registered run.
//! A path and a copied marker alone cannot distinguish a replacement directory.
use crate::Error;
use axum::http::StatusCode;
use same_file::Handle;
use std::{collections::HashMap, path::PathBuf, sync::Mutex};

const MISMATCH: Error = (StatusCode::CONFLICT, "verify_identity");
const UNAVAILABLE: Error = (StatusCode::SERVICE_UNAVAILABLE, "source_unavailable");

pub struct Directory {
    path: PathBuf,
    generation: u64,
    handle: Handle,
}

impl Directory {
    // Use the open handle, never a second path lookup, to identify this object.
    #[cfg(unix)]
    pub fn local_id(&self) -> Result<String, Error> {
        use std::os::unix::fs::MetadataExt;
        let meta = self.handle.as_file().metadata().map_err(|_| UNAVAILABLE)?;
        Ok(format!("unix-{:x}-{:x}", meta.dev(), meta.ino()))
    }

    #[cfg(windows)]
    pub fn local_id(&self) -> Result<String, Error> {
        let info =
            winapi_util::file::information(self.handle.as_file()).map_err(|_| UNAVAILABLE)?;
        Ok(format!(
            "win-{:x}-{:x}",
            info.volume_serial_number(),
            info.file_index()
        ))
    }

    pub fn check_id(&self, expected: &str) -> Result<(), Error> {
        if self.local_id()? != expected {
            return Err(MISMATCH);
        }
        Ok(())
    }

    pub async fn open(path: PathBuf, generation: u64) -> Result<Self, Error> {
        tokio::task::spawn_blocking(move || {
            // Avoid opening a named pipe in place of an unavailable directory.
            if !std::fs::metadata(&path).map_err(|_| UNAVAILABLE)?.is_dir() {
                return Err(UNAVAILABLE);
            }
            let handle = Handle::from_path(&path).map_err(|_| UNAVAILABLE)?;
            if !handle
                .as_file()
                .metadata()
                .map_err(|_| UNAVAILABLE)?
                .is_dir()
            {
                return Err(UNAVAILABLE);
            }
            Ok(Self {
                path,
                generation,
                handle,
            })
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    pub async fn verify(&self) -> Result<(), Error> {
        let current = Self::open(self.path.clone(), self.generation).await?;
        if current.handle != self.handle {
            return Err(MISMATCH);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Registry(Mutex<HashMap<String, Directory>>);

impl Registry {
    // Discovery and approval may consult successful bindings, but must
    // never open a directory or advance a generation on their own.
    pub fn accepts_generation(
        &self,
        run: &str,
        grant: Option<&crate::Grant>,
    ) -> Result<bool, Error> {
        let generation = grant.map_or(0, |g| g.generation);
        let entries = self.0.lock().map_err(|_| UNAVAILABLE)?;
        Ok(entries
            .get(run)
            .is_none_or(|known| generation >= known.generation))
    }

    pub fn check(&self, run: &str, candidate: &Directory) -> Result<(), Error> {
        let entries = self.0.lock().map_err(|_| UNAVAILABLE)?;
        Self::compare(entries.get(run), candidate)
    }

    pub fn bind(&self, run: &str, candidate: Directory) -> Result<(), Error> {
        let mut entries = self.0.lock().map_err(|_| UNAVAILABLE)?;
        Self::compare(entries.get(run), &candidate)?;
        entries.insert(run.to_owned(), candidate);
        Ok(())
    }

    // Check again at commit so concurrent first reads cannot bind two directories.
    fn compare(known: Option<&Directory>, candidate: &Directory) -> Result<(), Error> {
        if let Some(known) = known {
            if candidate.generation < known.generation {
                return Err((StatusCode::CONFLICT, "stale_response"));
            }
            if candidate.generation == known.generation
                && (candidate.path != known.path || candidate.handle != known.handle)
            {
                return Err(MISMATCH);
            }
        }
        Ok(())
    }
}
