//! Per-prim texture-entry edits use an isolated face selection. No asset ID
//! in this response can be pasted into an edit. Asset assignment goes through
//! the existing inventory and transfer checks in objects::apply.

use super::{App, BuildTool, objects};
use crate::world::inventory::{Inventory, actions, asset_ids::AssetIds};
use aurora_assets::material::PbrOverride;
use aurora_prim::te::{MAX_TES, TextureFace};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::app::mcp) struct Face {
    pub(super) face: u8,
    color: Option<[f32; 3]>,
    alpha: Option<f32>,
    fullbright: Option<bool>,
    glow: Option<f32>,
    shiny: Option<u8>,
    bump: Option<u8>,
    scale: Option<[f32; 2]>,
    offset: Option<[f32; 2]>,
    rotation_degrees: Option<f32>,
    planar: Option<bool>,
}

impl Face {
    fn validate(&self) -> Result<(), String> {
        if self.color.is_none()
            && self.alpha.is_none()
            && self.fullbright.is_none()
            && self.glow.is_none()
            && self.shiny.is_none()
            && self.bump.is_none()
            && self.scale.is_none()
            && self.offset.is_none()
            && self.rotation_degrees.is_none()
            && self.planar.is_none()
        {
            return Err("empty_face_patch".into());
        }
        if self
            .color
            .into_iter()
            .flatten()
            .chain(self.alpha)
            .chain(self.glow)
            .any(|v| !(0.0..=1.0).contains(&v))
            || self.shiny.is_some_and(|v| v > 3)
            || self.bump.is_some_and(|v| v > 17)
            || self.scale.into_iter().flatten().any(|v| !(-10000.0..=10000.0).contains(&v))
            || self.offset.into_iter().flatten().any(|v| !(-1.0..=1.0).contains(&v))
            || self.rotation_degrees.is_some_and(|v| !(-360.0..=360.0).contains(&v))
        {
            return Err("invalid_face_value".into());
        }
        Ok(())
    }

    fn patch(&self, f: &mut TextureFace) {
        if let Some(rgb) = self.color {
            f.color[..3].copy_from_slice(&rgb);
        }
        if let Some(a) = self.alpha {
            f.color[3] = a;
        }
        if let Some(g) = self.glow {
            f.glow = g;
        }
        if let Some([s, t]) = self.scale {
            f.scale_s = s;
            f.scale_t = t;
        }
        if let Some([s, t]) = self.offset {
            f.offset_s = s;
            f.offset_t = t;
        }
        if let Some(r) = self.rotation_degrees {
            f.rotation = r.to_radians();
        }
        if let Some(planar) = self.planar {
            f.media_flags = (f.media_flags & !6) | (u8::from(planar) << 1);
        }
        if let Some(lit) = self.fullbright {
            f.bump_shiny_fullbright = (f.bump_shiny_fullbright & !32) | (u8::from(lit) << 5);
        }
        if let Some(shiny) = self.shiny {
            f.bump_shiny_fullbright = (f.bump_shiny_fullbright & !192) | (shiny << 6);
        }
        if let Some(bump) = self.bump {
            f.bump_shiny_fullbright = (f.bump_shiny_fullbright & !31) | bump;
        }
    }

    // The simulator quantises colors and glow to bytes and offsets/rotation
    // to shorts. Compare only requested fields and account for a whole turn.
    pub(super) fn matches(&self, actual: &TextureFace) -> bool {
        let mut expected = *actual;
        self.patch(&mut expected);
        let delta = expected.rotation - actual.rotation;
        expected
            .color
            .into_iter()
            .zip(actual.color)
            .all(|(a, b)| (a - b).abs() <= 0.5 / 255.0 + 1e-5)
            && (expected.glow - actual.glow).abs() <= 0.5 / 255.0 + 1e-5
            && (expected.offset_s - actual.offset_s).abs() <= 0.000032
            && (expected.offset_t - actual.offset_t).abs() <= 0.000032
            && (expected.scale_s - actual.scale_s).abs() <= 0.00001
            && (expected.scale_t - actual.scale_t).abs() <= 0.00001
            && delta.sin().atan2(delta.cos()).abs() <= 0.0002
            && expected.bump_shiny_fullbright == actual.bump_shiny_fullbright
            && expected.media_flags == actual.media_flags
    }
}

pub(super) fn prepare(app: &App, idx: usize, patches: &[Face]) -> Result<Box<BuildTool>, String> {
    if patches.is_empty() || patches.len() > MAX_TES {
        return Err("invalid_face_count".into());
    }
    let mut tool = objects::individual(app, idx, true)?;
    let obj = app.world.objects.get(idx).ok_or("unknown_object")?;
    tool.refresh_selection_face_counts(&app.world, |id| app.scene.meshes.face_count(id));
    if !tool.face_count_known(&app.world, idx) {
        return Err("face_count_not_ready".into());
    }
    let count = tool.num_faces(&app.world, idx);
    let te = obj.te.as_ref().ok_or("texture_entry_not_ready")?;
    // An update retransmits the entire TE. Never fill in unknown sides.
    if count > te.faces.len() || count > MAX_TES {
        return Err("texture_entry_incomplete".into());
    }
    let mut ids = Vec::with_capacity(patches.len());
    for patch in patches {
        patch.validate()?;
        let i = usize::from(patch.face);
        if i >= count || ids.contains(&patch.face) {
            return Err("invalid_or_duplicate_face".into());
        }
        if te.faces[i].has_media() {
            return Err("media_face_requires_manual_review".into());
        }
        ids.push(patch.face);
    }
    tool.faces.insert(obj.key, ids);
    let chosen = tool.sel_te(&app.world);
    if chosen.len() != patches.len() || !patches.iter().all(|f| chosen.contains(&(idx, f.face))) {
        return Err("face_selection_changed".into());
    }
    Ok(tool)
}

pub(super) fn apply(app: &mut App, tool: &mut BuildTool, patches: &[Face]) {
    tool.edit_faces(&mut app.world, |te, _, i| {
        if let Some(patch) = patches.iter().find(|p| p.face == i) {
            patch.patch(te);
        }
    });
    objects::flush(app, tool);
}

// The same asset UUID rule as the viewer's Dev Toolbox and texture picker
// (LLFloaterTexturePicker). Never serialize the raw ExtraParams or LLSD.
fn asset(ids: &AssetIds, id: Uuid) -> Option<String> {
    (!id.is_nil()).then(|| ids.id(id).to_string())
}

fn overrides(ids: &AssetIds, p: PbrOverride) -> Value {
    if p == PbrOverride::default() {
        return Value::Null;
    }
    let transforms = p
        .transforms
        .map(|t| json!({"scale":t.scale,"offset":t.offset,"rotation_degrees":t.rotation.to_degrees()}));
    json!({"textures":p.textures.map(|id|asset(ids,id)),"base_color_factor":p.base_color_factor,
        "emissive_factor":p.emissive_factor,"metallic_factor":p.metallic_factor,"roughness_factor":p.roughness_factor,
        "alpha_mode":p.alpha_mode.map(|v|format!("{v:?}")),"alpha_cutoff":p.alpha_cutoff,
        "double_sided":p.double_sided,"transforms":transforms})
}

// Return inventory item IDs for a later aurora_apply, never asset IDs as
// items. Require the LLFloaterTexturePicker visibility rule and full rights
// on this exact original. Prefer a stable ID when several copies match.
fn visible_items(inv: &Inventory, ids: &AssetIds, show: bool, assets: impl Iterator<Item = Uuid>) -> HashMap<(Uuid, bool), Uuid> {
    let mut result = HashMap::new();
    if !show || !inv.can_preview(0) || inv.root.is_nil() {
        return result;
    }
    let wanted: HashSet<Uuid> = assets.filter(|a| !a.is_nil() && ids.shown(a)).collect();
    if wanted.is_empty() {
        return result;
    }
    for it in inv.items.values() {
        if !wanted.contains(&it.asset_id)
            || !matches!(it.asset_type, 0 | 15 | 57)
            || it.id.is_nil()
            || actions::held(inv, it) & actions::FULL != actions::FULL
            || !actions::under(inv, it.parent, inv.root)
            || inv.in_folder_type(it.id, 14)
            || crate::build::texture_copy::requires_contents(inv, it, inv.owner)
        {
            continue;
        }
        result
            .entry((it.asset_id, it.asset_type == 57))
            .and_modify(|old| *old = std::cmp::min(*old, it.id))
            .or_insert(it.id);
    }
    result
}

pub(super) fn inspect(app: &App, idx: usize) -> (Vec<Value>, bool) {
    let w = &app.world;
    let Some(o) = w.objects.get(idx) else { return (Vec::new(), false) };
    let Some(te) = &o.te else { return (Vec::new(), false) };
    let count = match o.visual_volume().sculpt.filter(|s| s.is_mesh()) {
        Some(m) => app.scene.meshes.face_count(&m.texture),
        None => Some(app.build.num_faces(w, idx)),
    };
    let Some(count) = count else { return (Vec::new(), false) };
    let ids = AssetIds::diagnostics(w);
    let relevant = te
        .faces
        .iter()
        .enumerate()
        .take(count.min(MAX_TES))
        .flat_map(|(i, tf)| [tf.texture, super::materials::material(&o.extra.render_materials, i as u8)]);
    let items = visible_items(&w.inventory, &ids, !w.rlva.has("showinv"), relevant);
    let mut faces = Vec::new();
    for (i, tf) in te.faces.iter().enumerate().take(count.min(MAX_TES)) {
        let material = super::materials::material(&o.extra.render_materials, i as u8);
        let over = BuildTool::gltf_override(w, idx, i as u8);
        let legacy = if tf.material_id.is_nil() {
            None
        } else {
            app.scene.legacy_mats.peek(&tf.material_id)
        };
        let maps = legacy.map(|m| {
            json!({"normal":asset(&ids,m.normal_map),"normal_st":m.normal_st,"normal_rotation_degrees":m.normal_rot.to_degrees(),
            "specular":asset(&ids,m.specular_map),"specular_st":m.specular_st,"specular_rotation_degrees":m.specular_rot.to_degrees(),
            "specular_color":m.specular_color,"specular_exponent":m.specular_exp,"environment":m.env_intensity,
            "alpha_mode":m.diffuse_alpha_mode,"alpha_cutoff":m.alpha_cutoff})
        });
        faces.push(json!({
            "face":i,"texture":asset(&ids,tf.texture),"material":asset(&ids,material),"legacy_material":asset(&ids,tf.material_id),
            "texture_item":items.get(&(tf.texture,false)), "material_item":items.get(&(material,true)),
            "legacy_maps":maps,"pbr_overrides":overrides(&ids,over),
            "color":&tf.color[..3],"alpha":tf.color[3],"glow":tf.glow,
            "fullbright":tf.fullbright(),"shiny":tf.shiny(),"bump":tf.bump(),"planar":tf.planar(),"media":tf.has_media(),
            "scale":[tf.scale_s,tf.scale_t],"offset":[tf.offset_s,tf.offset_t],"rotation_degrees":tf.rotation.to_degrees(),
        }));
    }
    let complete = faces.len() == count && count > 0;
    (faces, complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_item_ids_require_matching_kind_full_rights_and_visible_inventory() {
        let asset = Uuid::new_v4();
        let mut inv = Inventory::default();
        inv.owner = Uuid::new_v4();
        inv.root = Uuid::new_v4();
        let id = Uuid::new_v4();
        let hidden = AssetIds::new(&inv, [], false);
        inv.items.insert(
            id,
            aurora_net::inventory::InvItem {
                id,
                asset_id: asset,
                asset_type: 57,
                owner: inv.owner,
                parent: inv.root,
                owner_mask: actions::FULL,
                ..Default::default()
            },
        );
        inv.generation += 1;
        let shown = AssetIds::new(&inv, [], false);
        let query = |i: &Inventory, a: &AssetIds, show| visible_items(i, a, show, std::iter::once(asset));
        assert!(query(&inv, &hidden, true).is_empty());
        assert!(query(&inv, &shown, false).is_empty());
        let items = query(&inv, &shown, true);
        assert_eq!(items.get(&(asset, true)), Some(&id));
        assert!(!items.contains_key(&(asset, false)));
        inv.items.get_mut(&id).unwrap().owner_mask = actions::COPY;
        assert!(query(&inv, &shown, true).is_empty());
    }
    #[test]
    fn color_patch_preserves_texture_alpha_and_untouched_bits() {
        let mut f = TextureFace {
            texture: Uuid::new_v4(),
            color: [0.1, 0.1, 0.1, 0.7],
            bump_shiny_fullbright: 0x45,
            media_flags: 1,
            ..Default::default()
        };
        let old = f.texture;
        let patch = Face {
            color: Some([0.2, 0.4, 0.6]),
            fullbright: Some(true),
            planar: Some(true),
            ..Default::default()
        };
        patch.validate().unwrap();
        patch.patch(&mut f);
        assert_eq!(f.texture, old);
        assert_eq!(f.color, [0.2, 0.4, 0.6, 0.7]);
        assert!(f.fullbright() && f.has_media() && f.planar());
        assert_eq!((f.bump(), f.shiny()), (5, 1));
    }
    #[test]
    fn bad_or_empty_values_rejected_before_sending() {
        for patch in [
            Face::default(),
            Face {
                alpha: Some(f32::NAN),
                ..Default::default()
            },
            Face {
                scale: Some([1.0, f32::INFINITY]),
                ..Default::default()
            },
            Face {
                bump: Some(31),
                ..Default::default()
            },
        ] {
            assert!(patch.validate().is_err());
        }
        assert!(serde_json::from_value::<Face>(json!({"face":0,"texture":Uuid::new_v4()})).is_err());
    }
    #[test]
    fn mixed_values_survive_wire_quantisation_and_wrong_glow_fails() {
        use aurora_prim::te::{TextureEntry, pack_texture_entry, parse_texture_entry};
        let patch = Face {
            color: Some([0.412, 0.661, 0.193]),
            glow: Some(0.177),
            offset: Some([-0.32, 0.1]),
            rotation_degrees: Some(360.0),
            ..Default::default()
        };
        let mut te = TextureEntry::default();
        patch.patch(&mut te.faces[0]);
        let mut decoded = parse_texture_entry(&pack_texture_entry(&te, 1)).unwrap().faces[0];
        assert!(patch.matches(&decoded));
        decoded.glow = 0.8;
        assert!(!patch.matches(&decoded));
    }
}
