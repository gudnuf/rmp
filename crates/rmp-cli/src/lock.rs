//! One build at a time per project: an advisory lock on `.rmp/lock` (std's `File::lock`). The file holds
//! the holder's pid and command. A second command waits up to 600 s, then fails with `E_LOCKED`.

use crate::error::{CliError, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::time::{Duration, Instant};

pub struct ProjectLock {
    file: File,
}

pub fn acquire(root: &Path, command: &str, wait: Duration) -> Result<ProjectLock> {
    let dir = root.join(".rmp");
    std::fs::create_dir_all(&dir).map_err(|e| CliError::io(dir.display(), e))?;
    let path = dir.join("lock");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| CliError::io(path.display(), e))?;
    let started = Instant::now();
    let mut announced = false;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {
                let mut holder = String::new();
                let _ = file.seek(std::io::SeekFrom::Start(0));
                let _ = file.read_to_string(&mut holder);
                if !announced {
                    crate::output::step(
                        "lock",
                        &format!("waiting for {}", holder.trim()),
                        "…",
                        None,
                    );
                    announced = true;
                }
                if started.elapsed() >= wait {
                    return Err(CliError::new(
                        "E_LOCKED",
                        format!("another rmp command holds {}", path.display()),
                    )
                    .hint("wait for it to finish, then re-run")
                    .detail("holder", holder.trim()));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(TryLockError::Error(e)) => return Err(CliError::io(path.display(), e)),
        }
    }
    let _ = file.set_len(0);
    let _ = file.seek(std::io::SeekFrom::Start(0));
    let _ = write!(file, "pid {} rmp {command}", std::process::id());
    let _ = file.flush();
    Ok(ProjectLock { file })
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        let _ = self.file.unlock();
    }
}
