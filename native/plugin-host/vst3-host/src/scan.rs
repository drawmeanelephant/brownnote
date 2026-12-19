//! The `scan` role: one bundle in, one JSON line out, and no instance made.
use super::{
    bundle,
    factory::{ClassInfo, Factory, FactoryInfo, Kind, LoadError},
};
use serde::Serialize;
use std::{
    io::Write,
    path::{Path, PathBuf},
};

/// A bundle the helper could read.
#[derive(Serialize)]
pub struct Found {
    pub ok: bool,
    pub path: String,
    pub executable: String,
    pub artifact: String,
    pub factory: FactoryInfo,
    pub classes: Vec<ClassInfo>,
}

/// A bundle it could not.
#[derive(Serialize)]
pub struct Failed {
    pub ok: bool,
    pub path: String,
    pub code: &'static str,
    pub message: String,
}

/// `ExitCode` for each outcome.
pub const OK: u8 = 0;
pub const FAILED: u8 = 3;

/// Read the bundle at `path` and write the report to `out`. Exit code for
/// the process: 0 read, 3 refused.
pub fn run(path: &Path, out: &mut impl Write) -> u8 {
    match scan(path) {
        Ok(found) => match write(out, &found) {
            Ok(()) => OK,
            Err(_) => FAILED,
        },
        Err(failed) => {
            // The report is the only answer; if it cannot be written the
            // exit code still says the bundle was refused.
            let _ = write(out, &failed);
            FAILED
        }
    }
}

fn scan(path: &Path) -> Result<Found, Failed> {
    let show = || display(path);
    let resolved = bundle::resolve(path).map_err(|error| failure(show(), &error.into()))?;
    let factory = Factory::open(&resolved).map_err(|error| failure(show(), &error))?;
    Ok(Found {
        ok: true,
        path: display(&resolved.path),
        executable: display(&resolved.executable),
        artifact: factory.artifact().into(),
        factory: factory.info().clone(),
        classes: factory
            .classes()
            .iter()
            .filter(|class| class.kind != Kind::Other)
            .cloned()
            .collect(),
    })
}

fn failure(path: String, error: &LoadError) -> Failed {
    Failed {
        ok: false,
        path,
        code: error.code(),
        message: error.to_string(),
    }
}

fn write(out: &mut impl Write, report: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(report).map_err(std::io::Error::other)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Where a scan result says the loadable file is.
pub fn executable_of(report: &Found) -> PathBuf {
    PathBuf::from(&report.executable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_bundle_is_a_json_failure() {
        let mut out = Vec::new();
        let path = Path::new("/nonexistent/brownnote/Plugin.vst3");
        let missing = path.display();
        assert_eq!(run(path, &mut out), FAILED);
        let line = String::from_utf8(out).unwrap();
        assert_eq!(
            line,
            format!(
                "{{\"ok\":false,\"path\":\"{missing}\",\"code\":\"bundle-missing\",\"message\":\"the bundle does not exist\"}}\n"
            )
        );
    }

    #[test]
    fn a_report_ends_in_exactly_one_newline() {
        let mut out = Vec::new();
        let report = Found {
            ok: true,
            path: "/p".into(),
            executable: "/p/Contents/MacOS/p".into(),
            artifact: "00".into(),
            factory: FactoryInfo::default(),
            classes: Vec::new(),
        };
        write(&mut out, &report).unwrap();
        assert_eq!(out.last(), Some(&b'\n'));
        assert_eq!(out.iter().filter(|&&b| b == b'\n').count(), 1);
    }
}
