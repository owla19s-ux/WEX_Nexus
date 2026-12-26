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
    pub(crate) local_id: String,
}

impl Directory {
    // Use the open handle, never a second path lookup, to identify this object.
    #[cfg(unix)]
    fn id_from_metadata(meta: &std::fs::Metadata) -> String {
        use std::os::unix::fs::MetadataExt;
        format!("unix-{:x}-{:x}", meta.dev(), meta.ino())
    }

    #[cfg(windows)]
    fn id_from_handle(handle: &Handle) -> Result<String, Error> {
        let info = winapi_util::file::information(handle.as_file()).map_err(|_| UNAVAILABLE)?;
        Ok(format!(
            "win-{:x}-{:x}",
            info.volume_serial_number(),
            info.file_index()
        ))
    }

    pub fn check_id(&self, expected: &str) -> Result<(), Error> {
        if self.local_id != expected {
            return Err(MISMATCH);
        }
        Ok(())
    }

    pub async fn open(path: PathBuf, generation: u64) -> Result<Self, Error> {
        static OPENS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
        crate::bounded_read(&OPENS, UNAVAILABLE, move || {
            // Avoid opening a named pipe in place of an unavailable directory.
            if !std::fs::metadata(&path).map_err(|_| UNAVAILABLE)?.is_dir() {
                return Err(UNAVAILABLE);
            }
            let handle = Handle::from_path(&path).map_err(|_| UNAVAILABLE)?;
            let metadata = handle.as_file().metadata().map_err(|_| UNAVAILABLE)?;
            if !metadata.is_dir() {
                return Err(UNAVAILABLE);
            }
            #[cfg(unix)]
            let local_id = Self::id_from_metadata(&metadata);
            #[cfg(windows)]
            let local_id = Self::id_from_handle(&handle)?;
            Ok(Self {
                path,
                generation,
                handle,
                local_id,
            })
        })
        .await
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
    pub fn accepts_binding(
        &self,
        run: &crate::Run,
        grant: Option<&crate::Grant>,
    ) -> Result<bool, Error> {
        let generation = grant.map_or(0, |g| g.generation);
        let entries = self.0.lock().map_err(|_| UNAVAILABLE)?;
        let Some(known) = entries.get(&run.id) else {
            return Ok(true);
        };
        if generation != known.generation {
            return Ok(generation > known.generation);
        }
        let path = grant
            .and_then(|g| g.directory.as_ref())
            .unwrap_or(&run.directory);
        let pin = grant.and_then(|g| g.directory_id.as_deref());
        Ok(path == &known.path && pin.is_none_or(|id| id == known.local_id))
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

#[test]
fn directory_deadline_includes_waiting_for_a_worker() {
    use std::time::Duration;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let path = PathBuf::from("fixtures/a");
        let original = Directory::open(path.clone(), 1).await.unwrap();
        let (release, blocked) = std::sync::mpsc::channel();
        let (ready, started) = tokio::sync::oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            ready.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(5));
        });
        started.await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(Directory::open(path.clone(), 2), original.verify())
        })
        .await;
        release.send(()).unwrap();
        worker.await.unwrap();
        let (opened, verified) = result.expect("directory checks must bound queue time");
        assert_eq!(opened.err(), Some(UNAVAILABLE));
        assert_eq!(verified, Err(UNAVAILABLE));
        original.verify().await.unwrap();
        let current = Directory::open(path, 3).await.unwrap();
        assert_eq!(current.handle, original.handle);
    });
}
