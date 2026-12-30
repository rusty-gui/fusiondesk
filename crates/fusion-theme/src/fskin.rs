//! `.fskin` package export / import (ZIP container, stored entries only).
//!
//! A `.fskin` is a plain ZIP archive holding `manifest.json` +
//! `tokens.json` plus optional extras (`custom.css`, `assets/...`).
//! The writer is hand-rolled (local headers + central directory +
//! CRC-32, no compression) so the theme crate needs no zip dependency
//! and exported packages are byte-for-byte reproducible (fixed DOS
//! timestamp). The reader therefore only accepts *stored* (method 0)
//! entries; a deflated archive produced by an external zip tool is
//! rejected with [`FskinError::UnsupportedCompression`] instead of
//! being silently misread.
//!
//! Import is the trust boundary for community skins, so it validates
//! before anything is handed to the core:
//! - whole package and total uncompressed size <= [`MAX_SKIN_BYTES`]
//! - entry names: no absolute paths, no `..`/`.` components, no
//!   backslashes or drive letters (path traversal), no duplicates
//! - file types are allowlisted (json/css/images/fonts/text); script
//!   or executable files (`.js`, `.html`, `.svg`, `.exe`, ...) are
//!   rejected — skins contain no code
//! - every entry's CRC-32 is verified against the central directory
//! - `tokens.json` is required and goes through [`crate::load_tokens`]
//!   (deep-merge over defaults + full token validation)
//! - `custom.css`, if present, is returned already sanitized via
//!   [`crate::sanitize_custom_css`]

use crate::{ThemeError, MAX_SKIN_BYTES};
use fusion_proto::ThemeTokens;
use serde::{Deserialize, Serialize};

/// Emergency-reset hotkey. Core registers this globally; when it fires,
/// core applies [`reset_to_default`] so a broken/unreadable skin can
/// always be escaped without opening settings.
pub const RESET_HOTKEY: &str = "Ctrl+Shift+Alt+R";

/// Tokens applied by the emergency reset: the built-in dark defaults,
/// which are always readable regardless of the current skin state.
pub fn reset_to_default() -> ThemeTokens {
    crate::default_dark()
}

/// Upper bound on archive entries; a skin is a handful of files, so
/// anything beyond this is treated as a malformed/hostile package.
pub const MAX_SKIN_ENTRIES: usize = 512;

const TOKENS_NAME: &str = "tokens.json";
const MANIFEST_NAME: &str = "manifest.json";
const CUSTOM_CSS_NAME: &str = "custom.css";

/// File extensions allowed inside a skin. Deliberately an allowlist:
/// anything not listed (scripts, executables, HTML, SVG with its
/// embedded-script surface, archives, ...) is rejected on import and
/// export alike.
const ALLOWED_EXTENSIONS: &[&str] = &[
    "json", "css", "png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "ico", "txt", "md", "woff",
    "woff2", "ttf", "otf",
];

/// `manifest.json` contents. All fields default so a minimal or even
/// missing manifest still imports; lengths are capped on validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkinManifest {
    #[serde(default = "default_skin_name")]
    pub name: String,
    #[serde(default = "default_skin_version")]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    /// Whether the skin is designed for dark mode; decides which
    /// built-in palette partial tokens deep-merge over on import.
    #[serde(default = "default_dark_flag")]
    pub dark: bool,
}

fn default_skin_name() -> String {
    "Untitled Skin".into()
}
fn default_skin_version() -> String {
    "1.0.0".into()
}
fn default_dark_flag() -> bool {
    true
}

impl Default for SkinManifest {
    fn default() -> Self {
        Self {
            name: default_skin_name(),
            version: default_skin_version(),
            author: String::new(),
            description: String::new(),
            dark: true,
        }
    }
}

/// One extra file carried by a skin (everything except
/// `manifest.json` / `tokens.json`, which are surfaced separately).
#[derive(Debug, Clone, PartialEq)]
pub struct SkinFile {
    pub name: String,
    pub data: Vec<u8>,
}

/// A validated, ready-to-apply skin package.
#[derive(Debug, Clone, PartialEq)]
pub struct SkinPackage {
    pub manifest: SkinManifest,
    /// Tokens already deep-merged over the defaults and validated.
    pub tokens: ThemeTokens,
    /// Extra files (`custom.css` already sanitized, `assets/...`).
    pub files: Vec<SkinFile>,
}

impl SkinPackage {
    /// Sanitized `custom.css` contents, if the skin ships one.
    pub fn custom_css(&self) -> Option<String> {
        self.files
            .iter()
            .find(|f| f.name == CUSTOM_CSS_NAME)
            .map(|f| String::from_utf8_lossy(&f.data).into_owned())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FskinError {
    /// Package (or its uncompressed contents) exceeds the size cap.
    TooLarge(usize),
    /// Not a well-formed ZIP archive / CRC or structural mismatch.
    InvalidZip(String),
    /// Entry uses a compression method other than stored (0).
    UnsupportedCompression { file: String, method: u16 },
    /// Entry name would escape the skin directory or is malformed.
    UnsafePath(String),
    /// Entry type is not on the skin allowlist (scripts, executables…).
    ForbiddenFile(String),
    /// Same entry name appears twice.
    DuplicateFile(String),
    /// Required `tokens.json` is absent.
    MissingTokens,
    /// `manifest.json` is present but unusable.
    InvalidManifest(String),
    /// Token parsing/validation failed.
    Theme(ThemeError),
    /// Serializing manifest/tokens for export failed.
    Serialize(String),
}

impl std::fmt::Display for FskinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FskinError::TooLarge(n) => write!(f, "skin package too large: {n} bytes"),
            FskinError::InvalidZip(e) => write!(f, "invalid .fskin archive: {e}"),
            FskinError::UnsupportedCompression { file, method } => write!(
                f,
                "unsupported compression method {method} for {file} (only stored entries)"
            ),
            FskinError::UnsafePath(name) => write!(f, "unsafe path in skin package: {name:?}"),
            FskinError::ForbiddenFile(name) => {
                write!(f, "file type not allowed in skin package: {name:?}")
            }
            FskinError::DuplicateFile(name) => {
                write!(f, "duplicate file in skin package: {name:?}")
            }
            FskinError::MissingTokens => write!(f, "skin package has no tokens.json"),
            FskinError::InvalidManifest(e) => write!(f, "invalid manifest.json: {e}"),
            FskinError::Theme(e) => write!(f, "{e}"),
            FskinError::Serialize(e) => write!(f, "skin export serialization failed: {e}"),
        }
    }
}
impl std::error::Error for FskinError {}

impl From<ThemeError> for FskinError {
    fn from(e: ThemeError) -> Self {
        FskinError::Theme(e)
    }
}

// ---------------------------------------------------------------- CRC-32

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Standard ZIP CRC-32 (IEEE 802.3 polynomial, reflected).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = CRC_TABLE[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

// ------------------------------------------------------------- validation

/// Reject names that could escape the skin directory or smuggle code.
/// Directory entries (trailing `/`) are path-checked but carry no
/// extension requirement.
fn validate_entry_name(name: &str) -> Result<(), FskinError> {
    let unsafe_path = || FskinError::UnsafePath(name.to_string());
    if name.is_empty()
        || name.len() > 256
        || name.contains('\\')
        || name.contains(':')
        || name.starts_with('/')
        || name.chars().any(|c| c.is_control())
        // Windows drive letter, e.g. "C:/evil" or "C:evil".
        || (name.len() >= 2 && name.as_bytes()[1] == b':' && name.as_bytes()[0].is_ascii_alphabetic())
    {
        return Err(unsafe_path());
    }
    let is_dir = name.ends_with('/');
    let components: Vec<&str> = name.split('/').collect();
    for (i, part) in components.iter().enumerate() {
        if *part == ".." || *part == "." {
            return Err(unsafe_path());
        }
        // Empty component = "//" or a leading slash; only the final
        // empty component of a directory entry is legitimate.
        if part.is_empty() && !(is_dir && i == components.len() - 1) {
            return Err(unsafe_path());
        }
    }
    if is_dir {
        return Ok(());
    }
    let file_name = components.last().copied().unwrap_or("");
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext.is_empty() || !ALLOWED_EXTENSIONS.contains(&ext.as_str()) {
        return Err(FskinError::ForbiddenFile(name.to_string()));
    }
    Ok(())
}

fn validate_manifest(m: &SkinManifest) -> Result<(), FskinError> {
    for (field, value, cap) in [
        ("name", &m.name, 128usize),
        ("version", &m.version, 32),
        ("author", &m.author, 128),
        ("description", &m.description, 512),
    ] {
        if value.chars().count() > cap {
            return Err(FskinError::InvalidManifest(format!(
                "{field} exceeds {cap} characters"
            )));
        }
        if value.chars().any(|c| c.is_control()) {
            return Err(FskinError::InvalidManifest(format!(
                "{field} contains control characters"
            )));
        }
    }
    Ok(())
}

// ----------------------------------------------------------------- export

/// Package a skin as `.fskin` bytes (manifest + tokens only).
pub fn export_fskin(manifest: &SkinManifest, tokens: &ThemeTokens) -> Result<Vec<u8>, FskinError> {
    export_fskin_with_files(manifest, tokens, &[])
}

/// Package a skin with extra files (`custom.css`, `assets/...`).
/// Extra names go through the same validation as import, and may not
/// shadow `manifest.json` / `tokens.json`.
pub fn export_fskin_with_files(
    manifest: &SkinManifest,
    tokens: &ThemeTokens,
    extra_files: &[SkinFile],
) -> Result<Vec<u8>, FskinError> {
    crate::validate(tokens)?;
    let mut manifest = manifest.clone();
    if manifest.name.trim().is_empty() {
        manifest.name = default_skin_name();
    }
    if manifest.version.trim().is_empty() {
        manifest.version = default_skin_version();
    }
    validate_manifest(&manifest)?;

    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| FskinError::Serialize(e.to_string()))?;
    let tokens_json =
        serde_json::to_string_pretty(tokens).map_err(|e| FskinError::Serialize(e.to_string()))?;

    let mut entries: Vec<(String, Vec<u8>)> = vec![
        (MANIFEST_NAME.into(), manifest_json.into_bytes()),
        (TOKENS_NAME.into(), tokens_json.into_bytes()),
    ];
    for file in extra_files {
        validate_entry_name(&file.name)?;
        if file.name == MANIFEST_NAME || file.name == TOKENS_NAME {
            return Err(FskinError::DuplicateFile(file.name.clone()));
        }
        if entries.iter().any(|(n, _)| n == &file.name) {
            return Err(FskinError::DuplicateFile(file.name.clone()));
        }
        entries.push((file.name.clone(), file.data.clone()));
    }
    if entries.len() > MAX_SKIN_ENTRIES {
        return Err(FskinError::InvalidZip(format!(
            "too many files: {}",
            entries.len()
        )));
    }
    let total: usize = entries.iter().map(|(_, d)| d.len()).sum();
    if total > MAX_SKIN_BYTES {
        return Err(FskinError::TooLarge(total));
    }
    let zip = write_zip(&entries);
    if zip.len() > MAX_SKIN_BYTES {
        return Err(FskinError::TooLarge(zip.len()));
    }
    Ok(zip)
}

/// Hand-rolled ZIP writer: stored entries, UTF-8 names, fixed
/// 1980-01-01 DOS timestamp so exports are reproducible. Callers must
/// validate entry names/sizes first (tests use it directly to craft
/// hostile packages for the import path).
fn write_zip(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    const VERSION: u16 = 20;
    const FLAGS_UTF8: u16 = 0x0800;
    const DOS_TIME: u16 = 0;
    const DOS_DATE: u16 = 0x0021; // 1980-01-01
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;
        let local_offset = out.len() as u32;
        // Local file header.
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&FLAGS_UTF8.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes()); // compressed
        out.extend_from_slice(&size.to_le_bytes()); // uncompressed
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);
        // Central directory entry.
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&VERSION.to_le_bytes()); // version made by
        central.extend_from_slice(&VERSION.to_le_bytes()); // version needed
        central.extend_from_slice(&FLAGS_UTF8.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        central.extend_from_slice(&DOS_TIME.to_le_bytes());
        central.extend_from_slice(&DOS_DATE.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    // End of central directory.
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

// ----------------------------------------------------------------- import

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    bytes
        .get(offset..offset + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes
        .get(offset..offset + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn invalid_zip(msg: &str) -> FskinError {
    FskinError::InvalidZip(msg.to_string())
}

/// Parse and validate a `.fskin` package. On success the tokens are
/// merged over the appropriate built-in defaults and fully validated,
/// so core can apply the result directly.
pub fn import_fskin(bytes: &[u8]) -> Result<SkinPackage, FskinError> {
    if bytes.len() > MAX_SKIN_BYTES {
        return Err(FskinError::TooLarge(bytes.len()));
    }
    if bytes.len() < 22 {
        return Err(invalid_zip("file too short for a ZIP archive"));
    }
    // Locate the End Of Central Directory record: scan the tail
    // (22-byte record + up to 64KiB comment) backwards for its
    // signature, requiring the comment length to land exactly on EOF.
    let scan_start = bytes.len().saturating_sub(22 + 0xFFFF);
    let mut eocd: Option<usize> = None;
    let mut pos = bytes.len() - 22;
    loop {
        if read_u32(bytes, pos) == Some(0x0605_4B50) {
            let comment_len = read_u16(bytes, pos + 20).unwrap_or(0) as usize;
            if pos + 22 + comment_len == bytes.len() {
                eocd = Some(pos);
                break;
            }
        }
        if pos == scan_start {
            break;
        }
        pos -= 1;
    }
    let eocd = eocd.ok_or_else(|| invalid_zip("end of central directory not found"))?;
    let entry_count = read_u16(bytes, eocd + 10).unwrap_or(0) as usize;
    let cd_size = read_u32(bytes, eocd + 12).unwrap_or(0) as usize;
    let cd_offset = read_u32(bytes, eocd + 16).unwrap_or(0) as usize;
    if entry_count > MAX_SKIN_ENTRIES {
        return Err(invalid_zip("too many entries"));
    }
    if cd_offset.checked_add(cd_size).is_none_or(|end| end > eocd) {
        return Err(invalid_zip("central directory out of bounds"));
    }

    let mut manifest: Option<SkinManifest> = None;
    let mut tokens_json: Option<String> = None;
    let mut files: Vec<SkinFile> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut total_uncompressed: usize = 0;

    let mut cursor = cd_offset;
    for _ in 0..entry_count {
        if read_u32(bytes, cursor) != Some(0x0201_4B50) {
            return Err(invalid_zip("bad central directory entry"));
        }
        let flags = read_u16(bytes, cursor + 8).unwrap_or(0);
        let method = read_u16(bytes, cursor + 10).unwrap_or(0);
        let crc = read_u32(bytes, cursor + 16).unwrap_or(0);
        let compressed_size = read_u32(bytes, cursor + 20).unwrap_or(0) as usize;
        let uncompressed_size = read_u32(bytes, cursor + 24).unwrap_or(0) as usize;
        let name_len = read_u16(bytes, cursor + 28).unwrap_or(0) as usize;
        let extra_len = read_u16(bytes, cursor + 30).unwrap_or(0) as usize;
        let comment_len = read_u16(bytes, cursor + 32).unwrap_or(0) as usize;
        let local_offset = read_u32(bytes, cursor + 42).unwrap_or(0) as usize;
        let name_start = cursor + 46;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|end| *end <= cd_offset + cd_size)
            .ok_or_else(|| invalid_zip("entry name out of bounds"))?;
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|_| invalid_zip("entry name is not valid UTF-8"))?
            .to_string();
        cursor = name_end + extra_len + comment_len;
        if cursor > cd_offset + cd_size {
            return Err(invalid_zip("central directory entry overruns directory"));
        }

        validate_entry_name(&name)?;
        if seen.iter().any(|other| other.eq_ignore_ascii_case(&name)) {
            return Err(FskinError::DuplicateFile(name));
        }
        seen.push(name.clone());
        if name.ends_with('/') {
            continue; // directory entry: nothing to extract
        }
        if flags & 0x0001 != 0 {
            return Err(invalid_zip("encrypted entries are not supported"));
        }
        if method != 0 {
            return Err(FskinError::UnsupportedCompression { file: name, method });
        }
        if compressed_size != uncompressed_size {
            return Err(invalid_zip("stored entry size mismatch"));
        }
        total_uncompressed = total_uncompressed
            .checked_add(uncompressed_size)
            .ok_or(FskinError::TooLarge(usize::MAX))?;
        if total_uncompressed > MAX_SKIN_BYTES {
            return Err(FskinError::TooLarge(total_uncompressed));
        }

        // Cross-check the local header and slice out the data.
        if read_u32(bytes, local_offset) != Some(0x0403_4B50) {
            return Err(invalid_zip("bad local file header"));
        }
        let local_name_len = read_u16(bytes, local_offset + 26).unwrap_or(0) as usize;
        let local_extra_len = read_u16(bytes, local_offset + 28).unwrap_or(0) as usize;
        let local_name_start = local_offset + 30;
        let local_name_end = local_name_start
            .checked_add(local_name_len)
            .ok_or_else(|| invalid_zip("local header out of bounds"))?;
        let local_name = bytes
            .get(local_name_start..local_name_end)
            .ok_or_else(|| invalid_zip("local header out of bounds"))?;
        if local_name != name.as_bytes() {
            return Err(invalid_zip("local and central entry names differ"));
        }
        let data_start = local_name_end + local_extra_len;
        let data_end = data_start
            .checked_add(compressed_size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| invalid_zip("entry data out of bounds"))?;
        let data = &bytes[data_start..data_end];
        if crc32(data) != crc {
            return Err(invalid_zip("CRC-32 mismatch"));
        }

        match name.as_str() {
            MANIFEST_NAME => {
                let text = std::str::from_utf8(data)
                    .map_err(|_| FskinError::InvalidManifest("not valid UTF-8".into()))?;
                let parsed: SkinManifest = serde_json::from_str(text)
                    .map_err(|e| FskinError::InvalidManifest(e.to_string()))?;
                validate_manifest(&parsed)?;
                manifest = Some(parsed);
            }
            TOKENS_NAME => {
                tokens_json = Some(
                    std::str::from_utf8(data)
                        .map_err(|_| {
                            FskinError::Theme(ThemeError::Parse(
                                "tokens.json is not valid UTF-8".into(),
                            ))
                        })?
                        .to_string(),
                );
            }
            CUSTOM_CSS_NAME => {
                // Sanitize at the trust boundary so core never sees
                // external URLs / @import from a community skin.
                let css = String::from_utf8_lossy(data).into_owned();
                files.push(SkinFile {
                    name,
                    data: crate::sanitize_custom_css(&css).into_bytes(),
                });
            }
            _ => files.push(SkinFile {
                name,
                data: data.to_vec(),
            }),
        }
    }

    let tokens_json = tokens_json.ok_or(FskinError::MissingTokens)?;
    let manifest = manifest.unwrap_or_default();
    let tokens = crate::load_tokens(&tokens_json, manifest.dark)?;
    Ok(SkinPackage {
        manifest,
        tokens,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest() -> SkinManifest {
        SkinManifest {
            name: "Midnight".into(),
            version: "1.2.0".into(),
            author: "Gui".into(),
            description: "test skin".into(),
            dark: true,
        }
    }

    #[test]
    fn crc32_matches_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn export_import_round_trip() {
        let mut tokens = crate::default_dark();
        tokens.palette.insert("accent".into(), "#FF8800".into());
        tokens.material.corner_radius = 16;
        let zip = export_fskin(&sample_manifest(), &tokens).unwrap();
        // ZIP local-header magic.
        assert_eq!(&zip[0..4], b"PK\x03\x04");
        let pkg = import_fskin(&zip).unwrap();
        assert_eq!(pkg.manifest, sample_manifest());
        assert_eq!(pkg.tokens, tokens);
        assert!(pkg.files.is_empty());
        assert!(pkg.custom_css().is_none());
    }

    #[test]
    fn export_is_reproducible() {
        let a = export_fskin(&sample_manifest(), &crate::default_dark()).unwrap();
        let b = export_fskin(&sample_manifest(), &crate::default_dark()).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn extra_files_round_trip_and_css_sanitized() {
        let extra = vec![
            SkinFile {
                name: "custom.css".into(),
                data: b".a{color:red}\n@import url(http://evil.example/x.css);".to_vec(),
            },
            SkinFile {
                name: "assets/logo.png".into(),
                data: vec![0x89, b'P', b'N', b'G'],
            },
        ];
        let zip =
            export_fskin_with_files(&sample_manifest(), &crate::default_dark(), &extra).unwrap();
        let pkg = import_fskin(&zip).unwrap();
        assert_eq!(pkg.files.len(), 2);
        let css = pkg.custom_css().unwrap();
        assert!(css.contains(".a{color:red}"));
        assert!(!css.contains("evil.example"));
        assert_eq!(pkg.files[1].name, "assets/logo.png");
        assert_eq!(pkg.files[1].data, vec![0x89, b'P', b'N', b'G']);
    }

    #[test]
    fn light_skin_merges_over_light_defaults() {
        let manifest = SkinManifest {
            dark: false,
            ..sample_manifest()
        };
        // Partial tokens: only accent overridden.
        let zip = write_zip(&[
            (
                "manifest.json".into(),
                serde_json::to_vec(&manifest).unwrap(),
            ),
            (
                "tokens.json".into(),
                br##"{"palette":{"accent":"#FF0000"}}"##.to_vec(),
            ),
        ]);
        let pkg = import_fskin(&zip).unwrap();
        assert_eq!(pkg.tokens.palette["accent"], "#FF0000");
        assert_eq!(pkg.tokens.palette["textPrimary"], "#18181B"); // light default
    }

    #[test]
    fn missing_manifest_uses_defaults() {
        let zip = write_zip(&[(
            "tokens.json".into(),
            serde_json::to_vec(&crate::default_dark()).unwrap(),
        )]);
        let pkg = import_fskin(&zip).unwrap();
        assert_eq!(pkg.manifest, SkinManifest::default());
        assert_eq!(pkg.tokens, crate::default_dark());
    }

    #[test]
    fn missing_tokens_rejected() {
        let zip = write_zip(&[(
            "manifest.json".into(),
            serde_json::to_vec(&sample_manifest()).unwrap(),
        )]);
        assert_eq!(import_fskin(&zip).unwrap_err(), FskinError::MissingTokens);
    }

    #[test]
    fn path_traversal_rejected_on_import() {
        for evil in [
            "../evil.json",
            "assets/../../evil.json",
            "/abs/evil.json",
            "assets\\evil.json",
            "C:/evil.json",
            "./tokens.json",
            "assets//logo.png",
        ] {
            let zip = write_zip(&[
                (
                    "tokens.json".into(),
                    serde_json::to_vec(&crate::default_dark()).unwrap(),
                ),
                (evil.into(), b"x".to_vec()),
            ]);
            assert!(
                matches!(import_fskin(&zip), Err(FskinError::UnsafePath(_))),
                "expected UnsafePath for {evil:?}, got {:?}",
                import_fskin(&zip)
            );
        }
    }

    #[test]
    fn script_and_executable_files_rejected() {
        for evil in [
            "evil.js",
            "assets/payload.html",
            "icon.svg",
            "run.exe",
            "script.sh",
            "noextension",
        ] {
            let zip = write_zip(&[
                (
                    "tokens.json".into(),
                    serde_json::to_vec(&crate::default_dark()).unwrap(),
                ),
                (evil.into(), b"x".to_vec()),
            ]);
            assert!(
                matches!(import_fskin(&zip), Err(FskinError::ForbiddenFile(_))),
                "expected ForbiddenFile for {evil:?}, got {:?}",
                import_fskin(&zip)
            );
            // Export refuses to create such a package in the first place.
            let err = export_fskin_with_files(
                &sample_manifest(),
                &crate::default_dark(),
                &[SkinFile {
                    name: evil.into(),
                    data: b"x".to_vec(),
                }],
            )
            .unwrap_err();
            assert!(matches!(err, FskinError::ForbiddenFile(_)));
        }
    }

    #[test]
    fn duplicate_and_reserved_files_rejected() {
        let zip = write_zip(&[
            (
                "tokens.json".into(),
                serde_json::to_vec(&crate::default_dark()).unwrap(),
            ),
            ("custom.css".into(), b".a{}".to_vec()),
            ("custom.css".into(), b".b{}".to_vec()),
        ]);
        assert!(matches!(
            import_fskin(&zip),
            Err(FskinError::DuplicateFile(_))
        ));
        let err = export_fskin_with_files(
            &sample_manifest(),
            &crate::default_dark(),
            &[SkinFile {
                name: "tokens.json".into(),
                data: b"{}".to_vec(),
            }],
        )
        .unwrap_err();
        assert!(matches!(err, FskinError::DuplicateFile(_)));
    }

    #[test]
    fn oversized_package_rejected() {
        let big = vec![0u8; MAX_SKIN_BYTES + 1];
        assert_eq!(
            import_fskin(&big).unwrap_err(),
            FskinError::TooLarge(MAX_SKIN_BYTES + 1)
        );
        let err = export_fskin_with_files(
            &sample_manifest(),
            &crate::default_dark(),
            &[SkinFile {
                name: "assets/big.png".into(),
                data: vec![0u8; MAX_SKIN_BYTES],
            }],
        )
        .unwrap_err();
        assert!(matches!(err, FskinError::TooLarge(_)));
    }

    #[test]
    fn deflated_entry_rejected_with_clear_error() {
        let mut zip = export_fskin(&sample_manifest(), &crate::default_dark()).unwrap();
        // Patch the first entry's method (local header +8, central +10)
        // to 8 = deflate, as an external zip tool would produce.
        zip[8] = 8;
        let cd = zip
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("central directory present");
        zip[cd + 10] = 8;
        assert!(matches!(
            import_fskin(&zip),
            Err(FskinError::UnsupportedCompression { method: 8, .. })
        ));
    }

    #[test]
    fn corrupted_data_fails_crc() {
        let mut zip = export_fskin(&sample_manifest(), &crate::default_dark()).unwrap();
        // Flip a byte inside the first entry's data (after its header).
        let name_len = u16::from_le_bytes([zip[26], zip[27]]) as usize;
        zip[30 + name_len] ^= 0xFF;
        assert!(matches!(import_fskin(&zip), Err(FskinError::InvalidZip(_))));
    }

    #[test]
    fn garbage_and_truncated_archives_rejected_without_panic() {
        assert!(import_fskin(b"").is_err());
        assert!(import_fskin(b"not a zip at all, just text......").is_err());
        let zip = export_fskin(&sample_manifest(), &crate::default_dark()).unwrap();
        for cut in [10, zip.len() / 2, zip.len() - 1] {
            assert!(import_fskin(&zip[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn invalid_tokens_and_manifest_rejected() {
        let zip = write_zip(&[(
            "tokens.json".into(),
            br##"{"palette":{"accent":"red"}}"##.to_vec(),
        )]);
        assert!(matches!(
            import_fskin(&zip),
            Err(FskinError::Theme(ThemeError::InvalidColor { .. }))
        ));
        let zip = write_zip(&[
            ("manifest.json".into(), b"{not json".to_vec()),
            (
                "tokens.json".into(),
                serde_json::to_vec(&crate::default_dark()).unwrap(),
            ),
        ]);
        assert!(matches!(
            import_fskin(&zip),
            Err(FskinError::InvalidManifest(_))
        ));
    }

    #[test]
    fn export_rejects_invalid_tokens() {
        let mut tokens = crate::default_dark();
        tokens.palette.insert("accent".into(), "blue".into());
        assert!(matches!(
            export_fskin(&sample_manifest(), &tokens),
            Err(FskinError::Theme(ThemeError::InvalidColor { .. }))
        ));
    }

    #[test]
    fn emergency_reset_returns_readable_defaults() {
        assert_eq!(RESET_HOTKEY, "Ctrl+Shift+Alt+R");
        let tokens = reset_to_default();
        assert_eq!(tokens, crate::default_dark());
        crate::validate(&tokens).unwrap();
        let ratio =
            crate::contrast_ratio(&tokens.palette["textPrimary"], &tokens.palette["bgWindow"])
                .unwrap();
        assert!(ratio >= 4.5, "reset skin must be readable, got {ratio}");
    }

    #[test]
    fn bundled_default_skins_match_code_defaults() {
        // skins/default-{dark,light}/tokens.json are the on-disk form
        // of default_dark()/default_light(); keep them from drifting.
        for (dir, dark, expected) in [
            ("default-dark", true, crate::default_dark()),
            ("default-light", false, crate::default_light()),
        ] {
            let path = format!(
                "{}/../../skins/{dir}/tokens.json",
                env!("CARGO_MANIFEST_DIR")
            );
            let json =
                std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
            let loaded = crate::load_tokens(&json, dark).unwrap();
            assert_eq!(loaded, expected, "{dir} tokens.json drifted from code");
        }
    }
}
