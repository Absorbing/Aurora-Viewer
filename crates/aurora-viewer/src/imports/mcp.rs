//! File-side setup for a single agent import, on an existing scene worker.
//! The ordinary Imports queue handles encoding, map deduplication and fees.

use super::{Choice, Entry, Preferences, Source, files, mesh};
use aurora_assets::AssetError;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Asset {
    Texture,
    Material,
    Mesh,
    Sound,
    Animation,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Spec {
    kind: Asset,
    path: PathBuf,
    name: Option<String>,
    medium: Option<PathBuf>,
    low: Option<PathBuf>,
    lowest: Option<PathBuf>,
    physics: Option<PathBuf>,
    scale: Option<f32>,
    #[serde(default)]
    textures: bool,
    material_index: Option<usize>,
}

// Restrict nested reads only while the worker is loading the requested file.
// A simultaneous interactive import uses the ordinary viewer file policy.
thread_local! {
    static ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

struct Scope(Option<PathBuf>);

impl Drop for Scope {
    fn drop(&mut self) {
        ROOT.with(|root| root.replace(self.0.take()));
    }
}

pub(super) fn check_source(path: &Path) -> Result<(), AssetError> {
    ROOT.with(|root| {
        if let Some(base) = root.borrow().as_ref() {
            let file = path.canonicalize().map_err(|_| AssetError::invalid("missing import resource"))?;
            if !file.starts_with(base) || !file.is_file() {
                return Err(AssetError::invalid("resource outside import directory"));
            }
        }
        Ok(())
    })
}

fn resolve(base: &Path, relative: &Path) -> Result<PathBuf, String> {
    if relative
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir))
    {
        return Err("relative_file_required".into());
    }
    let path = base.join(relative);
    check_source(&path).map_err(|_| "invalid_import_file".to_string())?;
    Ok(path)
}

impl Spec {
    pub(crate) fn kind(&self) -> Asset {
        self.kind
    }

    pub(crate) fn display_name(&self) -> &str {
        self.name.as_deref().or_else(|| self.path.file_name()?.to_str()).unwrap_or_default()
    }

    pub(crate) fn is_mesh(&self) -> bool {
        self.kind == Asset::Mesh
    }

    pub(crate) fn load_in(self, base: &Path, prefs: Preferences, sound_limit: u32) -> Result<Entry, String> {
        if !base.is_absolute() || !base.is_dir() {
            return Err("absolute_import_directory_required".into());
        }
        let base = base.canonicalize().map_err(|_| "missing_import_directory")?;
        let _scope = Scope(ROOT.with(|root| root.replace(Some(base.clone()))));
        let started = std::time::SystemTime::now();
        let (result, before) = files::recording(|| self.read(&base, prefs, sound_limit));
        let mut entry = result?;
        files::stamp_read(&mut entry, &before, started);
        Ok(entry)
    }

    fn read(self, base: &Path, mut prefs: Preferences, sound_limit: u32) -> Result<Entry, String> {
        let path = resolve(base, &self.path)?;
        let choice = match self.kind {
            Asset::Texture => Choice::Texture,
            Asset::Material => Choice::Material,
            Asset::Mesh => Choice::Mesh,
            Asset::Sound => Choice::Sound,
            Asset::Animation => Choice::Animation,
        };
        let files = [self.lowest, self.low, self.medium, self.physics];
        if self.kind != Asset::Mesh && (files.iter().any(Option::is_some) || self.scale.is_some() || self.textures) {
            return Err("mesh_options_on_non_mesh".into());
        }
        if self.kind != Asset::Material && self.material_index.is_some() {
            return Err("material_index_on_non_material".into());
        }
        // Never pick up an old neighbouring LOD or collision file by accident.
        prefs.mesh_suffixes.fill(String::new());
        let mut entries = files::load(&path, choice, prefs.texture(), sound_limit, &prefs, false).map_err(|e| e.to_string())?;
        if entries.len() > 1 && self.material_index.is_none() {
            return Err("material_index_required".into());
        }
        let index = self.material_index.unwrap_or(0);
        if index >= entries.len() {
            return Err("invalid_material_index".into());
        }
        let mut entry = entries.swap_remove(index);
        // The interactive queue can split long sounds into multiple paid items.
        // One MCP quote and upload must always refer to a single item.
        if matches!(&entry.source, Some(Source::Sound(sound)) if sound.duration() > sound_limit as f32) {
            return Err("sound_exceeds_grid_duration_limit".into());
        }
        if let Some(name) = self.name {
            entry.name = name.trim().to_owned();
        }
        if entry.name.is_empty() || entry.name.len() > 63 || !crate::text_validation::Policy::PrintableNoPipe.accepts(&entry.name) {
            return Err("invalid_inventory_name".into());
        }
        entry.selected = true;
        if let Some(Source::Mesh(draft)) = &mut entry.source {
            if let Some(scale) = self.scale {
                if !scale.is_finite() || scale <= 0.0 {
                    return Err("invalid_mesh_scale".into());
                }
                draft.options.scale = scale;
            }
            draft.options.textures = self.textures;
            for (level, file) in files.into_iter().enumerate() {
                let Some(file) = file else { continue };
                let file = resolve(base, &file)?;
                if !file
                    .extension()
                    .is_some_and(|e| ["dae", "gltf", "glb"].iter().any(|ext| e.eq_ignore_ascii_case(ext)))
                {
                    return Err("invalid_companion_type".into());
                }
                let (scene, _) = files::read(&file)
                    .and_then(|bytes| files::mesh_scene(&file, &bytes, false, None, prefs.mesh_model_limit))
                    .map_err(|e| e.to_string())?;
                if level == 3 {
                    draft.physics_file = Some(Arc::new(scene));
                    draft.physics_path = Some(file);
                    draft.options.physics_source = 5;
                } else {
                    draft.lods[level].source = mesh::LodSource::File;
                    draft.lods[level].file = Some(Arc::new(scene));
                    draft.lods[level].path = Some(file);
                }
            }
            draft.fit_lod_targets();
        }
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn creator_loads_explicit_companions_and_material_maps() {
        let root = std::env::temp_dir().join(format!("aurora-creator-{}", uuid::Uuid::new_v4()));
        crate::imports::demo::fixtures(&root).expect("demo assets");
        let load = |value| {
            serde_json::from_value::<Spec>(value)
                .expect("spec")
                .load_in(&root, Preferences::default(), 30)
        };
        let mesh = load(json!({
            "kind":"mesh","path":"mesh-demo.dae","medium":"mesh-demo.dae",
            "physics":"mesh-demo-collision.dae","scale":1.2,"name":"Test"
        }))
        .expect("mesh");
        assert_eq!(mesh.name, "Test");
        let Some(Source::Mesh(draft)) = mesh.source else {
            panic!("mesh required")
        };
        assert!(draft.lods[2].file.is_some() && draft.lods[1].file.is_none());
        assert!(draft.physics_file.is_some());
        assert_eq!(draft.options.physics_source, 5);
        assert_eq!(draft.options.scale, 1.2);
        let mat = load(json!({"kind":"material","path":"material-demo.gltf","material_index":0})).expect("material");
        assert!(matches!(mat.source, Some(Source::Material { images, .. }) if images[0].is_some()));
        assert!(load(json!({"kind":"material","path":"material-demo.gltf","material_index":1})).is_err());
        assert!(load(json!({"kind":"texture","path":"texture-demo.png"})).is_ok());
        for (kind, path, choice) in [
            ("animation", "animation-demo.bvh", Choice::Animation),
            ("animation", "animation-demo.anim", Choice::Animation),
            ("sound", "sound-demo.wav", Choice::Sound),
        ] {
            let entry = load(json!({"kind":kind,"path":path})).expect("viewer import");
            assert!(Choice::of(&entry) == Some(choice));
            assert!(load(json!({"kind":kind,"path":path,"textures":true})).is_err());
        }
        assert!(load(json!({"kind":"animation","path":"sound-demo.wav"})).is_err());
        let sound = serde_json::from_value::<Spec>(json!({"kind":"sound","path":"sound-demo.wav"})).expect("sound");
        assert!(matches!(sound.load_in(&root, Preferences::default(), 0), Err(e) if e == "sound_exceeds_grid_duration_limit"));
        assert!(load(json!({"kind":"texture","path":"../texture-demo.png"})).is_err());
        assert!(load(json!({"kind":"texture","path":"texture-demo.png","physics":"mesh-demo.dae"})).is_err());
        assert!(load(json!({"kind":"mesh","path":"mesh-demo.dae","low":"absent.dae"})).is_err());
        std::fs::remove_dir_all(root).expect("remove fixtures");
    }
}
