//! Small filesystem, process and environment helpers.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::error::{Context, Error, Result};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Read a UTF-8 file with path context.
pub fn read_to_string(path: impl AsRef<Path>) -> Result<String> {
    let path = path.as_ref();
    fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

/// Write a file atomically by writing a unique sibling temporary file and
/// renaming it. The temporary name includes the process id and a per-process
/// atomic counter so concurrent writers targeting the same path cannot clobber
/// each other's staging file.
pub fn write_atomic(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> Result<()> {
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("creating directory {}", parent.display()))?;

    let file_name = path
        .file_name()
        .ok_or_else(|| Error::msg(format!("path {} has no file name", path.display())))?;

    let (tmp, mut file) = loop {
        let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut tmp_name = file_name.to_os_string();
        tmp_name.push(format!(".{}.{}.tmp", std::process::id(), counter));
        let tmp = parent.join(tmp_name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => break (tmp, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(Error::Io(error))
                    .with_context(|| format!("creating temporary file {}", tmp.display()));
            }
        }
    };

    if let Err(error) = file
        .write_all(contents.as_ref())
        .with_context(|| format!("writing {}", tmp.display()))
    {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = file
        .sync_all()
        .with_context(|| format!("syncing {}", tmp.display()))
    {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    drop(file);
    if let Err(error) = fs::rename(&tmp, path)
        .with_context(|| format!("renaming {} to {}", tmp.display(), path.display()))
    {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

/// Compute the SHA-256 digest of a file as lowercase hex.
pub fn sha256_file(path: impl AsRef<Path>) -> Result<String> {
    let path = path.as_ref();
    let mut file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("reading {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Recursively copy a directory tree.
pub fn copy_dir_all(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> Result<()> {
    let src = src.as_ref();
    let dst = dst.as_ref();
    fs::create_dir_all(dst).with_context(|| format!("creating {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("listing {}", src.display()))? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(entry.path(), &target)?;
        } else if file_type.is_symlink() {
            let link = fs::read_link(entry.path())?;
            #[cfg(unix)]
            {
                let _ = fs::remove_file(&target);
                std::os::unix::fs::symlink(&link, &target).with_context(|| {
                    format!("symlinking {} -> {}", target.display(), link.display())
                })?;
            }
            #[cfg(not(unix))]
            {
                fs::copy(entry.path(), &target)?;
            }
        } else {
            fs::copy(entry.path(), &target).with_context(|| {
                format!("copying {} to {}", entry.path().display(), target.display())
            })?;
        }
    }
    Ok(())
}

/// Remove a directory if it exists.
pub fn remove_dir_if_exists(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    if path.exists() {
        fs::remove_dir_all(path).with_context(|| format!("removing {}", path.display()))?;
    }
    Ok(())
}

/// Return whether an executable is available on `PATH`.
pub fn command_available(name: &str) -> bool {
    if name.contains('/') {
        return Path::new(name).is_file();
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).is_file()))
        .unwrap_or(false)
}

/// Build a minimal environment for recipe evaluation and build commands.
///
/// We deliberately do not inherit the whole environment so that variables
/// exported for one port cannot leak into the next. `PATH` and `LIBRARY_PATH`
/// are preserved, matching HaikuPorter's behaviour.
pub fn filtered_env() -> Vec<(String, String)> {
    let mut env = vec![
        ("LC_ALL".to_string(), "POSIX".to_string()),
        ("TERM".to_string(), "xterm".to_string()),
    ];
    for key in ["LIBRARY_PATH", "PATH", "HOME", "TMPDIR"] {
        if let Ok(value) = std::env::var(key) {
            env.push((key.to_string(), value));
        }
    }
    env
}

/// A captured command result.
#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub status: std::process::ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// Run a command and capture its output.
///
/// On a non-zero exit status the returned error contains both streams, which
/// makes build failures diagnosable without a second run.
pub fn run_capture(command: &mut Command) -> Result<CommandOutput> {
    command.stdin(Stdio::null());
    let output = command
        .output()
        .with_context(|| format!("running {}", display_command(command)))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(Error::Message(format!(
            "command failed with {}: {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            display_command(command),
            stdout.trim_end(),
            stderr.trim_end()
        )));
    }
    Ok(CommandOutput {
        status: output.status,
        stdout,
        stderr,
    })
}

fn display_command(command: &Command) -> String {
    let mut text = command.get_program().to_string_lossy().into_owned();
    for arg in command.get_args() {
        text.push(' ');
        let arg = arg.to_string_lossy();
        if arg.contains(' ') {
            text.push('\'');
            text.push_str(&arg);
            text.push('\'');
        } else {
            text.push_str(&arg);
        }
    }
    text
}

/// Current UNIX timestamp in seconds.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Render a UNIX timestamp as an RFC-3339-ish UTC string without pulling in a
/// date/time dependency.
pub fn format_timestamp(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hour, minute, second
    )
}

// Howard Hinnant's civil_from_days algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn write_atomic_concurrent_writers_do_not_corrupt_or_leave_temps() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        let payloads: Vec<String> = (0..8)
            .map(|index| format!("writer-{}-", index).repeat(512))
            .collect();
        let barrier = Barrier::new(payloads.len());

        std::thread::scope(|scope| {
            for payload in &payloads {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..20 {
                        write_atomic(path, payload.as_bytes()).expect("write atomic");
                    }
                });
            }
        });

        let final_contents = fs::read_to_string(&path).expect("read result");
        assert!(payloads.iter().any(|payload| payload == &final_contents));
        let entries: Vec<String> = fs::read_dir(dir.path())
            .expect("read temp dir")
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["state.json".to_string()]);
    }
}
