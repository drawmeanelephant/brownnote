//! Explicit desktop discovery. Only the isolated helper opens each bundle.
use super::helper;
use serde::Deserialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Deserialize)]
pub struct Class {
    pub name: String,
    pub vendor: String,
    pub id: String,
    pub kind: String,
}

#[derive(Default)]
pub struct Catalog {
    pub entries: Vec<(PathBuf, Class)>,
    pub errors: Vec<String>,
}

#[derive(Deserialize)]
struct Scan {
    #[serde(default)]
    classes: Vec<Class>,
    message: Option<String>,
}

pub fn scan(path: &Path) -> Result<Vec<Class>, String> {
    let helper = helper::vst3("scan")?;
    let mut child = Command::new(helper.program)
        .args(helper.args)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let output = child.stdout.take().ok_or("No scan pipe")?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = output
            .take(2 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("VST3 scan timed out or stopped".into());
            }
        }
    };
    let bytes = rx
        .recv_timeout(Duration::from_millis(500))
        .map_err(|_| "Scan pipe stalled")?
        .map_err(|e| e.to_string())?;
    let result: Scan = serde_json::from_slice(&bytes)
        .map_err(|_| format!("Invalid scanner response ({status})"))?;
    if let Some(message) = result.message {
        return Err(message);
    }
    if !status.success() || result.classes.is_empty() {
        return Err("No playable VST3 class".into());
    }
    Ok(result.classes)
}

fn collect(path: &Path, depth: u8, paths: &mut Vec<PathBuf>) {
    if paths.len() >= 512 {
        return;
    }
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vst3"))
    {
        paths.push(path.to_owned());
    } else if depth > 0
        && !path.is_symlink()
        && let Ok(children) = path.read_dir()
    {
        for entry in children.flatten() {
            collect(&entry.path(), depth - 1, paths);
        }
    }
}

pub fn discover(explicit: PathBuf, send: mpsc::Sender<Result<(PathBuf, Class), String>>) {
    let mut paths = Vec::new();
    if explicit.is_absolute() {
        collect(&explicit, 5, &mut paths);
    }
    if let Some(home) = std::env::var_os("HOME") {
        collect(
            &PathBuf::from(home).join("Library/Audio/Plug-Ins/VST3"),
            5,
            &mut paths,
        );
    }
    collect(Path::new("/Library/Audio/Plug-Ins/VST3"), 5, &mut paths);
    paths.sort();
    paths.dedup();
    for path in paths {
        match scan(&path) {
            Ok(classes) => {
                for class in classes {
                    if send.send(Ok((path.clone(), class))).is_err() {
                        return;
                    }
                }
            }
            Err(error) => {
                if send
                    .send(Err(format!("{} — {error}", path.display())))
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collection_treats_a_bundle_as_one_unit_and_accepts_mixed_case() {
        let mut paths = vec![];
        collect(Path::new("/Piano.VsT3"), 0, &mut paths);
        collect(Path::new("/Other.clap"), 0, &mut paths);
        assert_eq!(paths, [PathBuf::from("/Piano.VsT3")]);
    }
}
