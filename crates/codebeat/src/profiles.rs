//! Persistent storage for measured plugin quantisation profiles.
//!
//! Measured profiles live in `~/.cache/codebeat/profiles.toml`. A hand-written
//! override may live in `~/.config/codebeat/profiles.toml`; it always wins and
//! the win is logged.

use clap_host::{Anchor, HostProfile, Rounding};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const CACHE_RELATIVE: &str = ".cache/codebeat/profiles.toml";
const CONFIG_RELATIVE: &str = ".config/codebeat/profiles.toml";

/// Key format shared by cache and override files.
pub fn profile_key(plugin_id: &str, plugin_version: &str) -> String {
    format!("{plugin_id}@{plugin_version}")
}

#[derive(Debug)]
pub enum ProfileStoreError {
    MissingHome,
    Io { path: PathBuf, source: io::Error },
    Parse { path: PathBuf, message: String },
    Serialize(String),
}

impl Display for ProfileStoreError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingHome => write!(f, "HOME is not set; cannot locate profile files"),
            Self::Io { path, source } => {
                write!(f, "profile file {}: {source}", path.display())
            }
            Self::Parse { path, message } => {
                write!(f, "invalid profile file {}: {message}", path.display())
            }
            Self::Serialize(message) => write!(f, "failed to serialise profiles: {message}"),
        }
    }
}

impl std::error::Error for ProfileStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub profile: HostProfile,
    pub source: ProfileSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileSource {
    Cache(PathBuf),
    Override(PathBuf),
}

#[derive(Debug)]
pub struct ProfileStore {
    cache_path: PathBuf,
    override_path: PathBuf,
    cache: BTreeMap<String, HostProfile>,
    overrides: BTreeMap<String, HostProfile>,
}

impl ProfileStore {
    /// Loads the cache and override files from their standard `$HOME` locations.
    pub fn load_default() -> Result<Self, ProfileStoreError> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(ProfileStoreError::MissingHome)?;
        Self::load(home.join(CACHE_RELATIVE), home.join(CONFIG_RELATIVE))
    }

    /// Loads profiles from explicit cache and override paths. Missing files are
    /// treated as empty.
    pub fn load(
        cache_path: impl Into<PathBuf>,
        override_path: impl Into<PathBuf>,
    ) -> Result<Self, ProfileStoreError> {
        let cache_path = cache_path.into();
        let override_path = override_path.into();
        let cache = read_profiles(&cache_path)?;
        let overrides = read_profiles(&override_path)?;
        Ok(Self {
            cache_path,
            override_path,
            cache,
            overrides,
        })
    }

    pub fn cache_path(&self) -> &Path {
        &self.cache_path
    }

    /// Resolves the effective profile for a plugin. An override wins over the
    /// cache and logs that it did so.
    pub fn resolve(&self, plugin_id: &str, plugin_version: &str) -> Option<ResolvedProfile> {
        let key = profile_key(plugin_id, plugin_version);
        if let Some(&profile) = self.overrides.get(&key) {
            if self.cache.contains_key(&key) {
                eprintln!(
                    "codebeat: profile override {} wins over cached profile for {key}",
                    self.override_path.display()
                );
            } else {
                eprintln!(
                    "codebeat: using profile override {} for {key}",
                    self.override_path.display()
                );
            }
            return Some(ResolvedProfile {
                profile,
                source: ProfileSource::Override(self.override_path.clone()),
            });
        }
        self.cache.get(&key).map(|&profile| ResolvedProfile {
            profile,
            source: ProfileSource::Cache(self.cache_path.clone()),
        })
    }

    /// Inserts or replaces one measured profile in the cache and writes the
    /// whole cache file back atomically.
    pub fn cache_profile(
        &mut self,
        plugin_id: &str,
        plugin_version: &str,
        profile: HostProfile,
    ) -> Result<(), ProfileStoreError> {
        let key = profile_key(plugin_id, plugin_version);
        self.cache.insert(key, profile);
        write_profiles(&self.cache_path, &self.cache)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfilesFile {
    #[serde(default)]
    profiles: BTreeMap<String, StoredProfile>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grid: Option<u64>,
    #[serde(default = "default_stored_anchor")]
    anchor: StoredAnchor,
    #[serde(default = "default_stored_rounding")]
    round: StoredRounding,
}

impl From<HostProfile> for StoredProfile {
    fn from(profile: HostProfile) -> Self {
        Self {
            grid: profile.grid,
            anchor: StoredAnchor::from(profile.anchor),
            round: StoredRounding::from(profile.round),
        }
    }
}

impl From<StoredProfile> for HostProfile {
    fn from(profile: StoredProfile) -> Self {
        Self {
            grid: profile.grid,
            anchor: profile.anchor.into(),
            round: profile.round.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredAnchor {
    #[default]
    StreamStart,
    BlockStart,
}

fn default_stored_anchor() -> StoredAnchor {
    StoredAnchor::StreamStart
}

impl From<Anchor> for StoredAnchor {
    fn from(anchor: Anchor) -> Self {
        match anchor {
            Anchor::StreamStart => Self::StreamStart,
            Anchor::BlockStart => Self::BlockStart,
        }
    }
}

impl From<StoredAnchor> for Anchor {
    fn from(anchor: StoredAnchor) -> Self {
        match anchor {
            StoredAnchor::StreamStart => Anchor::StreamStart,
            StoredAnchor::BlockStart => Anchor::BlockStart,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredRounding {
    #[default]
    Floor,
    Ceil,
    Nearest,
}

fn default_stored_rounding() -> StoredRounding {
    StoredRounding::Floor
}

impl From<Rounding> for StoredRounding {
    fn from(rounding: Rounding) -> Self {
        match rounding {
            Rounding::Floor => Self::Floor,
            Rounding::Ceil => Self::Ceil,
            Rounding::Nearest => Self::Nearest,
        }
    }
}

impl From<StoredRounding> for Rounding {
    fn from(rounding: StoredRounding) -> Self {
        match rounding {
            StoredRounding::Floor => Rounding::Floor,
            StoredRounding::Ceil => Rounding::Ceil,
            StoredRounding::Nearest => Rounding::Nearest,
        }
    }
}

fn read_profiles(path: &Path) -> Result<BTreeMap<String, HostProfile>, ProfileStoreError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(source) => {
            return Err(ProfileStoreError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let parsed: ProfilesFile =
        toml::from_str(&content).map_err(|err| ProfileStoreError::Parse {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
    Ok(parsed
        .profiles
        .into_iter()
        .map(|(key, profile)| (key, profile.into()))
        .collect())
}

fn write_profiles(
    path: &Path,
    profiles: &BTreeMap<String, HostProfile>,
) -> Result<(), ProfileStoreError> {
    let file = ProfilesFile {
        profiles: profiles
            .iter()
            .map(|(key, &profile)| (key.clone(), profile.into()))
            .collect(),
    };
    let serialized = toml::to_string_pretty(&file)
        .map_err(|err| ProfileStoreError::Serialize(err.to_string()))?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| ProfileStoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let temp_path = path.with_extension(format!("toml.tmp-{}", std::process::id()));
    fs::write(&temp_path, serialized).map_err(|source| ProfileStoreError::Io {
        path: temp_path.clone(),
        source,
    })?;
    fs::rename(&temp_path, path).map_err(|source| ProfileStoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let unique = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "codebeat-profile-test-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn cache(&self) -> PathBuf {
            self.0.join("cache/profiles.toml")
        }

        fn overrides(&self) -> PathBuf {
            self.0.join("config/profiles.toml")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn surge() -> HostProfile {
        HostProfile {
            grid: Some(32),
            anchor: Anchor::StreamStart,
            round: Rounding::Floor,
        }
    }

    #[test]
    fn missing_files_resolve_to_none() {
        let dir = TempDir::new();
        let store = ProfileStore::load(dir.cache(), dir.overrides()).unwrap();
        assert!(store.resolve("plugin", "1.0").is_none());
    }

    #[test]
    fn cache_round_trips_and_preserves_other_entries() {
        let dir = TempDir::new();
        let mut store = ProfileStore::load(dir.cache(), dir.overrides()).unwrap();
        store.cache_profile("org.surge", "1.0", surge()).unwrap();
        let sample_exact = HostProfile::default();
        store
            .cache_profile("com.digital-suburban.dexed", "0.9", sample_exact)
            .unwrap();

        let reloaded = ProfileStore::load(dir.cache(), dir.overrides()).unwrap();
        let resolved = reloaded.resolve("org.surge", "1.0").unwrap();
        assert_eq!(resolved.profile, surge());
        assert!(matches!(resolved.source, ProfileSource::Cache(_)));
        assert_eq!(
            reloaded
                .resolve("com.digital-suburban.dexed", "0.9")
                .unwrap()
                .profile,
            sample_exact
        );
        // Version is part of the key.
        assert!(reloaded.resolve("org.surge", "2.0").is_none());
    }

    #[test]
    fn override_wins_over_cache_and_accepts_defaults() {
        let dir = TempDir::new();
        let mut store = ProfileStore::load(dir.cache(), dir.overrides()).unwrap();
        store.cache_profile("org.surge", "1.0", surge()).unwrap();
        fs::create_dir_all(dir.overrides().parent().unwrap()).unwrap();
        fs::write(
            dir.overrides(),
            "[profiles.\"org.surge@1.0\"]\ngrid = 48\nanchor = \"block_start\"\nround = \"nearest\"\n\n[profiles.\"org.partial@1.0\"]\ngrid = 16\n",
        )
        .unwrap();

        let store = ProfileStore::load(dir.cache(), dir.overrides()).unwrap();
        let resolved = store.resolve("org.surge", "1.0").unwrap();
        assert_eq!(
            resolved.profile,
            HostProfile {
                grid: Some(48),
                anchor: Anchor::BlockStart,
                round: Rounding::Nearest,
            }
        );
        assert!(matches!(resolved.source, ProfileSource::Override(_)));
        assert_eq!(
            store.resolve("org.partial", "1.0").unwrap().profile,
            HostProfile {
                grid: Some(16),
                anchor: Anchor::StreamStart,
                round: Rounding::Floor,
            }
        );
    }

    #[test]
    fn malformed_file_reports_path() {
        let dir = TempDir::new();
        fs::create_dir_all(dir.cache().parent().unwrap()).unwrap();
        fs::write(dir.cache(), "not = [valid toml").unwrap();
        let err = ProfileStore::load(dir.cache(), dir.overrides()).unwrap_err();
        assert!(matches!(err, ProfileStoreError::Parse { .. }));
    }
}
