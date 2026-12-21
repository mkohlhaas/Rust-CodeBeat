use crate::error::ClapHostError;
use clack_host::prelude::PluginEntry;
use std::ffi::CString;
use std::path::Path;

pub(crate) struct SelectedPlugin {
    pub entry_index: usize,
    pub id: CString,
    pub name: String,
    pub version: String,
}

pub(crate) fn load_bundle_entries(path: &Path) -> Result<Vec<PluginEntry>, ClapHostError> {
    if !path.exists() {
        return Err(ClapHostError::BundleNotFound(path.display().to_string()));
    }

    if path.is_dir() {
        let mut files = Vec::new();
        let read_dir = std::fs::read_dir(path)
            .map_err(|e| ClapHostError::LoadFailed(format!("{}: {e}", path.display())))?;
        for entry in read_dir {
            let entry = entry
                .map_err(|e| ClapHostError::LoadFailed(format!("{}: {e}", path.display())))?;
            let file_path = entry.path();
            if file_path.is_file()
                && file_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("clap"))
            {
                files.push(file_path);
            }
        }
        files.sort();

        if files.is_empty() {
            return Err(ClapHostError::LoadFailed(format!(
                "directory bundle {} contains no .clap libraries",
                path.display()
            )));
        }

        let mut entries = Vec::with_capacity(files.len());
        for file in files {
            let entry = unsafe { PluginEntry::load(&file) }.map_err(|e| {
                ClapHostError::LoadFailed(format!("{}: {e}", file.display()))
            })?;
            entries.push(entry);
        }
        Ok(entries)
    } else {
        let entry = unsafe { PluginEntry::load(path) }
            .map_err(|e| ClapHostError::LoadFailed(format!("{}: {e}", path.display())))?;
        Ok(vec![entry])
    }
}

pub(crate) fn select_plugin(
    entries: &[PluginEntry],
    wanted_id: Option<&str>,
) -> Result<SelectedPlugin, ClapHostError> {
    for (entry_index, entry) in entries.iter().enumerate() {
        let Some(factory) = entry.get_plugin_factory() else {
            continue;
        };
        for descriptor in factory.plugin_descriptors() {
            let Some(id) = descriptor.id() else {
                continue;
            };
            let id_str = id.to_string_lossy();
            if let Some(wanted) = wanted_id
                && id_str.as_ref() != wanted {
                    continue;
                }
            let name = descriptor
                .name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| id_str.clone().into_owned());
            let version = descriptor
                .version()
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Ok(SelectedPlugin {
                entry_index,
                id: id.to_owned(),
                name,
                version,
            });
        }
    }

    if let Some(wanted) = wanted_id {
        Err(ClapHostError::PluginNotFound(format!(
            "no plugin with id {wanted:?}"
        )))
    } else {
        Err(ClapHostError::PluginNotFound(
            "bundle exposes no plugins".to_string(),
        ))
    }
}
