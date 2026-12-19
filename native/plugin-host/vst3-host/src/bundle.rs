//! Resolving a `.vst3` bundle to the Mach-O the helper loads, and checking
//! that file before any of its code runs.
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

/// The most a bundle's metadata may be read in, as for the identity hash.
const MAX_HASH_BYTES: u64 = 1 << 30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BundleError {
    /// The path the app named does not exist.
    Missing,
    /// A directory without a loadable file in `Contents/MacOS`.
    NoExecutable,
    /// The file is not a Mach-O.
    NotMachO,
    /// The Mach-O has no slice this helper can load.
    UnsupportedArchitecture(Vec<Arch>),
    Io(String),
}

impl BundleError {
    /// The protocol error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Missing => "bundle-missing",
            Self::NoExecutable => "executable-missing",
            Self::NotMachO => "not-macho",
            Self::UnsupportedArchitecture(_) => "unsupported-architecture",
            Self::Io(_) => "io-error",
        }
    }
}

impl std::fmt::Display for BundleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("the bundle does not exist"),
            Self::NoExecutable => f.write_str("the bundle has no file in Contents/MacOS to load"),
            Self::NotMachO => f.write_str("the bundle's file is not a Mach-O"),
            Self::UnsupportedArchitecture(found) => write!(
                f,
                "the plugin is built for {} but this helper is {}",
                describe(found),
                Arch::host().name()
            ),
            Self::Io(message) => write!(f, "{message}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Arm64,
    Other(u32),
}

impl Arch {
    /// The architecture this helper was built for.
    pub fn host() -> Self {
        #[cfg(target_arch = "aarch64")]
        return Self::Arm64;
        #[cfg(target_arch = "x86_64")]
        return Self::X86_64;
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        return Self::Other(0);
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Arm64 => "arm64",
            Self::Other(id) => {
                // The four values the helper can name; anything else is a number.
                match id {
                    0x0000_0007 => "i386",
                    0x0000_000C => "arm",
                    _ => "an unknown architecture",
                }
            }
        }
    }
}

fn describe(archs: &[Arch]) -> String {
    match archs {
        [] => "no architecture".into(),
        [one] => one.name().into(),
        many => format!(
            "{} and {}",
            many[..many.len() - 1]
                .iter()
                .map(|a| a.name())
                .collect::<Vec<_>>()
                .join(", "),
            many[many.len() - 1].name()
        ),
    }
}

/// A bundle (or a bare Mach-O) the helper can load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// The path the app named.
    pub path: PathBuf,
    /// The Mach-O to load.
    pub executable: PathBuf,
    /// Every slice the file holds; at least one is [`Arch::host`].
    pub architectures: Vec<Arch>,
}

/// Resolve `path` and check its architecture. Nothing is loaded here.
pub fn resolve(path: &Path) -> Result<Resolved, BundleError> {
    if !path.exists() {
        return Err(BundleError::Missing);
    }
    let executable = if path.is_dir() {
        let macos = path.join("Contents/MacOS");
        if !macos.is_dir() {
            return Err(BundleError::NoExecutable);
        }
        match plist_executable(path) {
            Some(named) if macos.join(&named).is_file() => macos.join(named),
            _ => first_file(&macos)?,
        }
    } else {
        path.to_path_buf()
    };
    let architectures = mach_o_architectures(&executable)?;
    if !architectures.iter().any(|&a| a == Arch::host()) {
        return Err(BundleError::UnsupportedArchitecture(architectures));
    }
    Ok(Resolved {
        path: path.to_path_buf(),
        executable,
        architectures,
    })
}

/// `CFBundleExecutable` from the bundle's `Info.plist`, when CoreFoundation
/// can read one. A binary or absent plist falls back to the first file.
#[cfg(target_os = "macos")]
fn plist_executable(bundle: &Path) -> Option<String> {
    crate::macos::bundle_executable(bundle)
}

#[cfg(not(target_os = "macos"))]
fn plist_executable(_bundle: &Path) -> Option<String> {
    None
}

fn first_file(macos: &Path) -> Result<PathBuf, BundleError> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(macos)
        .map_err(|e| BundleError::Io(format!("{}: {e}", macos.display())))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    files.into_iter().next().ok_or(BundleError::NoExecutable)
}

/// The CPU types in a Mach-O file: a fat header's slices, or the one slice.
pub fn mach_o_architectures(path: &Path) -> Result<Vec<Arch>, BundleError> {
    let mut file =
        File::open(path).map_err(|e| BundleError::Io(format!("{}: {e}", path.display())))?;
    let mut head = [0u8; 4096];
    let count = file
        .read(&mut head)
        .map_err(|e| BundleError::Io(format!("{}: {e}", path.display())))?;
    let bytes = &head[..count];
    let be =
        |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let le =
        |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    // Fat: big-endian header, then 20-byte slices (32-bit offsets) or 32-byte (64-bit).
    if bytes.len() >= 8 && (be(0) == 0xCAFE_BABE || be(0) == 0xCAFE_BABF) {
        let wide = be(0) == 0xCAFE_BABF;
        let stride = if wide { 32 } else { 20 };
        let arch = |cpu: u32| match cpu {
            0x0100_0007 => Arch::X86_64,
            0x0100_000C => Arch::Arm64,
            other => Arch::Other(other),
        };
        return Ok((0..be(4))
            .filter_map(|index| {
                let at = 8 + index as usize * stride;
                (at + 4 <= bytes.len()).then(|| arch(be(at)))
            })
            .collect());
    }
    // Thin: the 64-bit little-endian header, or its 32-bit sibling.
    let cpu = match bytes.len().checked_sub(8).filter(|_| bytes.len() >= 8) {
        Some(_) if [0xCF, 0xFA, 0xED, 0xFE] == bytes[..4] => Some(le(4)),
        Some(_) if [0xCE, 0xFA, 0xED, 0xFE] == bytes[..4] => Some(le(4)),
        _ => None,
    };
    match cpu {
        Some(0x0100_0007) => Ok(vec![Arch::X86_64]),
        Some(0x0100_000C) => Ok(vec![Arch::Arm64]),
        Some(other) => Ok(vec![Arch::Other(other)]),
        None => Err(BundleError::NotMachO),
    }
}

/// SHA-256 of a file, as 64 lowercase hex digits. It is the plugin's
/// `artifact` identity, so it reads the whole file.
pub fn sha256_file(path: &Path) -> Result<String, BundleError> {
    let mut file =
        File::open(path).map_err(|e| BundleError::Io(format!("{}: {e}", path.display())))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut total = 0u64;
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| BundleError::Io(format!("{}: {e}", path.display())))?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > MAX_HASH_BYTES {
            return Err(BundleError::Io(format!(
                "{}: larger than {} bytes",
                path.display(),
                MAX_HASH_BYTES
            )));
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_path_is_missing_and_an_empty_dir_has_no_executable() {
        let dir = std::env::temp_dir().join(format!("bn-vst3-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            resolve(&dir.join("Missing.vst3")),
            Err(BundleError::Missing)
        );

        let empty = dir.join("Empty.vst3/Contents/MacOS");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            resolve(&dir.join("Empty.vst3")),
            Err(BundleError::NoExecutable)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mach_o_headers_name_their_slices() {
        let dir = std::env::temp_dir().join(format!("bn-vst3-macho-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let fat: Vec<u8> = [0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 2]
            .into_iter()
            .chain((0x0100_0007u32).to_be_bytes())
            .chain([0; 16])
            .chain((0x0100_000Cu32).to_be_bytes())
            .chain([0; 16])
            .collect();
        assert_eq!(
            mach_o_architectures(&write("fat", &fat)).unwrap(),
            vec![Arch::X86_64, Arch::Arm64]
        );
        let thin = [0xCF, 0xFA, 0xED, 0xFE]
            .into_iter()
            .chain((0x0100_000Cu32).to_le_bytes())
            .chain([0; 32])
            .collect::<Vec<u8>>();
        assert_eq!(
            mach_o_architectures(&write("thin", &thin)).unwrap(),
            vec![Arch::Arm64]
        );
        assert_eq!(
            mach_o_architectures(&write("text", b"not a mach-o file at all")).unwrap_err(),
            BundleError::NotMachO
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_bundle_executable_comes_from_the_plist_then_the_first_file() {
        let dir = std::env::temp_dir().join(format!("bn-vst3-plist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let macos = dir.join("A.vst3/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        let thin: Vec<u8> = [0xCF, 0xFA, 0xED, 0xFE]
            .into_iter()
            .chain((0x0100_000Cu32).to_le_bytes())
            .chain([0; 32])
            .collect();
        let x86: Vec<u8> = [0xCF, 0xFA, 0xED, 0xFE]
            .into_iter()
            .chain((0x0100_0007u32).to_le_bytes())
            .chain([0; 32])
            .collect();
        std::fs::write(macos.join("Aaa"), &x86).unwrap();
        std::fs::write(macos.join("Real"), &thin).unwrap();
        std::fs::write(
            dir.join("A.vst3/Contents/Info.plist"),
            r#"<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Real</string></dict></plist>"#,
        )
        .unwrap();
        let resolved = resolve(&dir.join("A.vst3")).unwrap();
        assert_eq!(resolved.executable, macos.join("Real"));
        // Without a readable name the first file decides, and here it is the
        // wrong architecture for this helper.
        std::fs::create_dir_all(dir.join("B.vst3/Contents")).unwrap();
        std::fs::rename(
            dir.join("A.vst3/Contents/MacOS"),
            dir.join("B.vst3/Contents/MacOS"),
        )
        .unwrap();
        if Arch::host() == Arch::Arm64 {
            assert_eq!(
                resolve(&dir.join("B.vst3")),
                Err(BundleError::UnsupportedArchitecture(vec![Arch::X86_64]))
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_artifact_hash_is_sha256() {
        let dir = std::env::temp_dir().join(format!("bn-vst3-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bytes");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
