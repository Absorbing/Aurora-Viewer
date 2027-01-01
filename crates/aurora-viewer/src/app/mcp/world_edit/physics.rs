//! Physics flags belong to the root. ExtraPhysics is per prim. Preserve the
//! simulator values unless explicitly patched, including on child edits.
use super::{App, build};
use crate::build::edits::{FLAGS_PHANTOM, FLAGS_TEMPORARY_ON_REZ, FLAGS_USE_PHYSICS};
use aurora_llsd::Llsd;
use aurora_net::build::{BuildCmd, PhysicsParams};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Shape {
    Prim,
    None,
    ConvexHull,
}

impl Shape {
    fn code(self) -> u8 {
        match self {
            Self::Prim => 0,
            Self::None => 1,
            Self::ConvexHull => 2,
        }
    }
}
fn shape(s: u8) -> Option<&'static str> {
    match s {
        0 => Some("prim"),
        1 => Some("none"),
        2 => Some("convex_hull"),
        _ => None,
    }
}
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::app::mcp) struct Physics {
    physical: Option<bool>,
    phantom: Option<bool>,
    shape: Option<Shape>,
    friction: Option<f32>,
    density: Option<f32>,
    restitution: Option<f32>,
    gravity_multiplier: Option<f32>,
}

pub(super) fn inspect(app: &App, idx: usize) -> Result<Value, String> {
    let w = &app.world;
    let o = w.objects.get(idx).ok_or("unknown_object")?;
    let root = w.objects.get(build::root_of(w, idx)).ok_or("unknown_root")?;
    let flags = root.update_flags;
    let p = app.build.physics.get(&o.full_id);
    let values = p.filter(|_| app.build.physics_materials_known.contains(&o.full_id));
    Ok(json!({"physical":flags & FLAGS_USE_PHYSICS !=0,"phantom":flags & FLAGS_PHANTOM !=0,
        "temporary":flags & FLAGS_TEMPORARY_ON_REZ !=0,
        "shape":p.and_then(|x|shape(x.shape_type)),"friction":values.map(|x|x.friction),
        "density":values.map(|x|x.density),"gravity_multiplier":values.map(|x|x.gravity_multiplier),
        "restitution":values.map(|x|x.restitution)}))
}

pub(super) fn number(v: &Llsd) -> Option<f32> {
    match v {
        Llsd::Integer(_) | Llsd::Real(_) => Some(v.as_f32()).filter(|n| n.is_finite()),
        _ => None,
    }
}

pub(super) fn received(data: &Llsd) -> Option<PhysicsParams> {
    let shape_type = number(&data["PhysicsShapeType"])?;
    if ![0.0, 1.0, 2.0].contains(&shape_type) {
        return None;
    }
    Some(PhysicsParams {
        shape_type: shape_type as u8,
        friction: number(&data["Friction"])?,
        density: number(&data["Density"])?,
        restitution: number(&data["Restitution"])?,
        gravity_multiplier: number(&data["GravityMultiplier"])?,
    })
}

impl Physics {
    pub(super) fn flags(&self) -> bool {
        self.physical.is_some() || self.phantom.is_some()
    }
    pub(super) fn extra(&self) -> bool {
        self.shape.is_some()
            || self.friction.is_some()
            || self.density.is_some()
            || self.gravity_multiplier.is_some()
            || self.restitution.is_some()
    }
    pub(super) fn validate(&self, is_root: bool) -> Result<(), String> {
        if !self.flags() && !self.extra() {
            return Err("empty_physics_patch".into());
        }
        if !is_root && self.flags() {
            return Err("physical_and_phantom_require_root".into());
        }
        if is_root && matches!(self.shape, Some(Shape::None)) {
            return Err("physics_none_requires_child".into());
        }
        if self.friction.is_some_and(|n| !(0.0..=255.0).contains(&n))
            || self.restitution.is_some_and(|n| !(0.0..=1.0).contains(&n))
            || self.density.is_some_and(|n| !(1.0..=22587.0).contains(&n))
            || self.gravity_multiplier.is_some_and(|n| !(-1.0..=28.0).contains(&n))
        {
            return Err("physics_out_of_range".into());
        }
        Ok(())
    }
    fn patched(&self, old: Option<PhysicsParams>) -> Result<PhysicsParams, String> {
        // A shape-only GetObjectPhysicsData response does not supply defaults
        // for the missing values. Refuse a partial edit in that case.
        let missing = "physics_material_values_unavailable";
        Ok(PhysicsParams {
            shape_type: self.shape.map(Shape::code).or_else(|| old.map(|p| p.shape_type)).ok_or(missing)?,
            friction: self.friction.or_else(|| old.map(|p| p.friction)).ok_or(missing)?,
            density: self.density.or_else(|| old.map(|p| p.density)).ok_or(missing)?,
            restitution: self.restitution.or_else(|| old.map(|p| p.restitution)).ok_or(missing)?,
            gravity_multiplier: self
                .gravity_multiplier
                .or_else(|| old.map(|p| p.gravity_multiplier))
                .ok_or(missing)?,
        })
    }
    pub(super) fn command(&self, app: &mut App, idx: usize, old: Option<PhysicsParams>) -> Result<BuildCmd, String> {
        let w = &app.world;
        let root_idx = build::root_of(w, idx);
        self.validate(root_idx == idx)?;
        let o = w.objects.get(idx).ok_or("unknown_object")?;
        let root = w.objects.get(root_idx).ok_or("unknown_root")?;
        if root.parent_id != 0 || build::select_type(w, idx) != build::SelectType::World {
            return Err("physics_requires_world_prim".into());
        }
        if matches!(self.shape, Some(Shape::Prim))
            && let Some(mesh) = o.visual_volume().sculpt.filter(|s| s.is_mesh())
        {
            let id = mesh.texture;
            let meshes = &app.scene.meshes;
            let lookup = || {
                let view = meshes.view(&id)?;
                let convex = view.header.physics_convex.and_then(|r| view.bytes.section(r));
                aurora_assets::mesh_physics::has_physics_shape(&view.header, convex)
            };
            if app.build.mesh_physics.ask(id, lookup) != Some(true) {
                return Err("mesh_physics_shape_missing_or_unloaded".into());
            }
        }
        let handle = o.key.region;
        let local_id = o.key.local_id;
        let f = root.update_flags;
        let physics = self.physical.unwrap_or(f & FLAGS_USE_PHYSICS != 0);
        let phantom = self.phantom.unwrap_or(f & FLAGS_PHANTOM != 0);
        let temporary = f & FLAGS_TEMPORARY_ON_REZ != 0;
        if self.extra() {
            let params = self.patched(old)?;
            if root_idx == idx && params.shape_type == 1 {
                return Err("physics_none_requires_child".into());
            }
            Ok(BuildCmd::SetPhysicsParams {
                handle,
                local_id,
                physics,
                temporary,
                phantom,
                params,
            })
        } else {
            Ok(BuildCmd::SetFlags {
                handle,
                local_id,
                physics,
                temporary,
                phantom,
            })
        }
    }
    pub(super) fn matches(&self, flags: Option<u32>, actual: Option<PhysicsParams>) -> bool {
        let close = |wanted: Option<f32>, have: f32| wanted.is_none_or(|v| (v - have).abs() < 0.001);
        (!self.flags()
            || flags.is_some_and(|f| {
                self.physical.is_none_or(|p| p == (f & FLAGS_USE_PHYSICS != 0))
                    && self.phantom.is_none_or(|p| p == (f & FLAGS_PHANTOM != 0))
            }))
            && (!self.extra()
                || actual.is_some_and(|p| {
                    self.shape.is_none_or(|s| s.code() == p.shape_type)
                        && close(self.friction, p.friction)
                        && close(self.density, p.density)
                        && close(self.restitution, p.restitution)
                        && close(self.gravity_multiplier, p.gravity_multiplier)
                }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_flags_and_child_only_none_cannot_cross() {
        let flags = Physics {
            physical: Some(true),
            ..Default::default()
        };
        let none = Physics {
            shape: Some(Shape::None),
            ..Default::default()
        };
        assert!(flags.validate(false).is_err() && flags.validate(true).is_ok());
        assert!(none.validate(true).is_err() && none.validate(false).is_ok());
        assert!(!flags.matches(None, None));
        assert!(flags.matches(Some(FLAGS_USE_PHYSICS), None));
    }
    #[test]
    fn partial_material_edit_never_invents_defaults() {
        let edit = Physics {
            friction: Some(0.2),
            ..Default::default()
        };
        assert!(edit.patched(None).is_err());
        let prev = PhysicsParams {
            density: 272.0,
            shape_type: 2,
            ..Default::default()
        };
        let next = edit.patched(Some(prev)).unwrap();
        assert_eq!(next, PhysicsParams { friction: 0.2, ..prev });
        assert!(edit.matches(None, Some(next)));
        assert!(!edit.matches(None, Some(prev)));
        assert!(received(&aurora_llsd::llsd_map! {"PhysicsShapeType"=>1}).is_none());
    }
    #[test]
    fn invalid_material_values_are_rejected() {
        for p in [
            Physics::default(),
            Physics {
                density: Some(-1.0),
                ..Default::default()
            },
            Physics {
                friction: Some(f32::NAN),
                ..Default::default()
            },
            Physics {
                restitution: Some(1.01),
                ..Default::default()
            },
        ] {
            assert!(p.validate(true).is_err());
        }
    }
}
