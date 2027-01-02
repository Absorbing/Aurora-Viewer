//! A separate BuildTool owns the agent's selection. Revalidate the whole
//! linkset on every poll, including while waiting for properties.
use super::{Action, App, Step, Surface, Work, worn};
use crate::build::{self, BuildTool, EditMode, SelectType, materials::GltfUpdate};
use crate::world::inventory::actions;
use aurora_net::{NetCommand, build::BuildCmd};
use glam::{Quat, Vec3};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RezPath {
    #[default]
    Camera,
    Vertical,
}

impl RezPath {
    fn origin(self, target: Vec3, eye: impl FnOnce() -> Vec3) -> Vec3 {
        match self {
            Self::Camera => eye(),
            Self::Vertical => target + Vec3::Z * 2.0,
        }
    }
}

#[test]
fn mcp_vertical_rez_never_consults_the_camera() {
    let target = Vec3::new(128., 10., 40.);
    assert_eq!(
        RezPath::Vertical.origin(target, || panic!("camera used")),
        Vec3::new(128., 10., 42.)
    );
    assert_eq!(RezPath::default().origin(target, || Vec3::X), Vec3::X);
}

// The requested centre is not a hit. Search at the requested XY, even
// for a camera ray, so an intervening wall cannot change the destination.
// Keep the search inside the existing 16 m inventory candidate check.
const MAX_REZ_DROP: f32 = 16.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct RezSurface {
    pub point: Vec3,
    pub object: Option<Uuid>,
}

impl RezSurface {
    pub(super) fn find(world: &crate::world::World, scene: &crate::scene::Scene, center: Vec3, half_height: f32) -> Option<Self> {
        // Start just above the requested centre so points on a surface
        // are pickable, without hitting a ceiling two metres overhead.
        let start = center + Vec3::Z * 0.25;
        let far = MAX_REZ_DROP + half_height + 0.25;
        let (mut point, support) = scene.creation_surface(world, (start, -Vec3::Z), far, &mut Vec::new())?;
        let object = if let Some(idx) = support {
            let o = world.objects.get(idx)?;
            if Some(o.key.region) != world.main_region || o.is_client_preview() || o.full_id.is_nil() {
                return None;
            }
            build::contents_drop::surface_allowed(world, idx).ok()?;
            Some(o.full_id)
        } else {
            // A probe that starts underground is not a ground intersection.
            point.z = world.ground_height(point)?;
            None
        };
        (point.is_finite() && point.z <= start.z && start.z - point.z <= far).then_some(Self { point, object })
    }

    pub(super) fn detail(self) -> Value {
        json!({"position":self.point.to_array(),"object":self.object})
    }

    pub(super) fn missing(center: Vec3) -> Step {
        Step::Finish(
            json!({"ok":false,"error":"rez_no_surface","submitted":false,"target":center.to_array(),
            "hint":"Choose a point just above loaded terrain or a visible platform in this region."}),
        )
    }
}

#[test]
fn mcp_rez_finds_the_platform_below_an_airborne_target_and_addresses_that_prim() {
    let (mut world, scene, idx) = crate::scene::picking::tests::scene_with_rez_platform();
    crate::world::inventory::demo::seed(&mut world.inventory, world.agent_id);
    let target = Vec3::new(140.0, 130.0, 2502.0);
    let surface = RezSurface::find(&world, &scene, target, 0.0).expect("loaded sky platform");
    let support = world.objects.get(idx).unwrap().full_id;
    assert_eq!(surface.object, Some(support));
    assert!(surface.point.abs_diff_eq(Vec3::new(140.0, 130.0, 2500.5), 0.001));
    for path in [RezPath::Vertical, RezPath::Camera] {
        let eye = path.origin(target, || target + Vec3::new(2.0, 0.0, 1.0));
        let command = crate::app::inventory_drag::mcp_rez(
            &world,
            Uuid::from_u128(8100),
            eye,
            (surface.point, surface.object.and_then(|id| world.objects.index_of_uuid(&id))),
            true,
        )
        .unwrap();
        let BuildCmd::RezInventory(rez) = command else {
            panic!("inventory rez")
        };
        assert_eq!(rez.target, support);
        assert_eq!(rez.ray_start, eye);
        assert_eq!(rez.ray_end, surface.point);
        assert!(rez.ray_end.z < target.z && rez.selected && !rez.remove);
    }
    let miss = target + Vec3::X * 2.0;
    assert!(RezSurface::find(&world, &scene, miss, 0.0).is_none());
    assert!(RezSurface::find(&world, &scene, target + Vec3::Z * 20.0, 0.0).is_none());
    let Step::Finish(reply) = RezSurface::missing(miss) else {
        panic!("must not submit")
    };
    assert_eq!(reply["submitted"], false);
    assert_eq!(reply["error"], "rez_no_surface");
}

#[test]
fn mcp_rez_finds_ground_instead_of_sending_the_avatar_height_as_land() {
    let (world, scene, _) = crate::scene::picking::tests::scene_with_rez_platform();
    let mut target = Vec3::new(140.0, 130.0, 0.0);
    let ground = world.ground_height(target).unwrap();
    target.z = ground + 1.2;
    let hit = RezSurface::find(&world, &scene, target, 0.0).unwrap();
    assert!(hit.object.is_none());
    assert_eq!(hit.point, Vec3::new(target.x, target.y, ground));
    assert!(RezSurface::find(&world, &scene, target - Vec3::Z * 4.0, 0.0).is_none());
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Placement {
    Region([f32; 3]),
    Forward {
        forward_m: f32,
        #[serde(default)]
        right_m: f32,
        #[serde(default)]
        up_m: f32,
    },
}
impl Placement {
    fn at(self, origin: Vec3, heading: Vec3) -> Result<Vec3, String> {
        match self {
            Self::Region(point) => Ok(Vec3::from_array(point)),
            Self::Forward { forward_m, right_m, up_m } => {
                if !(0.5..=64.).contains(&forward_m) || !(-64.0..=64.).contains(&right_m) || !(-64.0..=64.).contains(&up_m) {
                    return Err("invalid_forward_offset".into());
                }
                let forward = Vec3::new(heading.x, heading.y, 0.).try_normalize().ok_or("unknown_heading")?;
                Ok(origin + forward * forward_m + forward.cross(Vec3::Z) * right_m + Vec3::Z * up_m)
            }
        }
    }
    pub fn resolve(self, app: &App) -> Result<Vec3, String> {
        point(app, self.at(app.world.agent.position, app.world.agent.forward())?.to_array())
    }
}
#[test]
fn forward_uses_avatar_heading_and_local_right() {
    let p = Placement::Forward {
        forward_m: 4.,
        right_m: 2.,
        up_m: 1.,
    };
    assert_eq!(p.at(Vec3::ZERO, Vec3::new(0., 1., 1.)).unwrap(), Vec3::new(2., 4., 1.));
    assert!(p.at(Vec3::ZERO, Vec3::Z).is_err());
}

// AlertMessage carries no transaction ID. Only report a refusal received
// after this request, and never substitute a named failure for another item.
pub(super) struct RezFeedback {
    sent: Instant,
    name: String,
    pub(super) message: Option<String>,
    alert: u64,
}

impl RezFeedback {
    pub(super) fn new(world: &crate::world::World, name: String) -> Self {
        Self {
            sent: Instant::now(),
            name,
            message: None,
            alert: world.recent_alerts.back().map_or(0, |a| a.0),
        }
    }

    fn matches(&self, message: &str) -> bool {
        let lower = message.trim().to_lowercase();
        if !build::deep_perms::rez_refusal(&lower, "")
            && !lower.starts_with("failed to rez ")
            && !lower.starts_with("failed to calculate rez position")
        {
            return false;
        }
        for marker in ["rez object ", "rez object: ", "rez the object ", "rez "] {
            if let Some((_, tail)) = lower.split_once(marker)
                && let Some(quote @ ('\'' | '"')) = tail.chars().next()
            {
                let name = self.name.to_lowercase();
                return !name.is_empty() && tail.starts_with(&format!("{quote}{name}{quote}"));
            }
        }
        true
    }

    fn record(&mut self, message: &str) {
        if self.message.is_none() && self.matches(message) {
            self.message = Some(message.chars().filter(|c| !c.is_control()).take(512).collect());
        }
    }

    fn event(&mut self, sent: Instant, event: &aurora_net::NetEvent, same_region: bool) {
        if sent < self.sent {
            return;
        }
        match event {
            aurora_net::NetEvent::Alert { message } => self.record(message),
            aurora_net::NetEvent::Chat(chat) if same_region && chat.source_type == aurora_net::ChatSourceType::System => {
                self.record(&chat.message)
            }
            _ => {}
        }
    }
}

#[test]
fn rez_only_relays_new_simulator_refusals_while_waiting() {
    use aurora_net::NetEvent;
    let sent = Instant::now();
    let mut receipt = RezFeedback {
        sent,
        name: "RC40".into(),
        message: None,
        alert: 0,
    };
    let message = "Can't rez object: failed to calculate rez position.";
    let event = NetEvent::Alert { message: message.into() };
    receipt.event(sent - Duration::from_millis(1), &event, true);
    receipt.record("Region restart in 5 minutes");
    receipt.record("Failed to rez 'Other'");
    receipt.record("Can't rez object: 'Other'");
    receipt.record("Can't rez object 'Another' on parcel");
    assert!(receipt.message.is_none());
    assert!(receipt.matches("Can't rez object 'RC40' on parcel"));
    use aurora_net::{ChatMessage, ChatSourceType, ChatType};
    let chat = |source_type| {
        NetEvent::Chat(ChatMessage {
            from_name: "System".into(),
            source_id: Uuid::nil(),
            owner_id: Uuid::nil(),
            source_type,
            chat_type: ChatType::Normal,
            region: None,
            position: Vec3::ZERO,
            message: message.into(),
        })
    };
    receipt.event(sent, &chat(ChatSourceType::Agent), true);
    receipt.event(sent, &chat(ChatSourceType::Object), true);
    receipt.event(sent, &chat(ChatSourceType::System), false);
    assert!(receipt.message.is_none());
    receipt.event(sent, &chat(ChatSourceType::System), true);
    assert_eq!(receipt.message.take().as_deref(), Some(message));
    receipt.event(sent, &event, true);
    assert_eq!(receipt.message.as_deref(), Some(message));
}

pub(super) struct Edit {
    pub check: super::materials::Check,
    swap: super::replace::Swap,
    rez_target: Option<Vec3>,
    rez_surface: Option<RezSurface>,
    rez_feedback: Option<RezFeedback>,
    action: Action,
    tool: Option<Box<BuildTool>>,
    linked: bool,
    before: Option<HashSet<Uuid>>,
    lookup: Option<Lookup>,
    interaction: Option<Instant>,
}

// Fetch uncached names through the viewer's individual property query, which
// preserves the user's selection. Pace large linksets and allow partial data.
struct Lookup {
    ids: Vec<Uuid>,
    pending: HashSet<Uuid>,
    next: usize,
    after: Instant,
    deadline: Instant,
}

pub(super) fn name(app: &App, id: Uuid) -> Option<&str> {
    app.build.props.get(&id).map(|p| p.name.as_str()).filter(|s| !s.trim().is_empty())
}

fn names(app: &mut App, lookup: &mut Option<Lookup>, ids: impl Iterator<Item = Uuid>) -> bool {
    let now = Instant::now();
    let query = lookup.get_or_insert_with(|| Lookup {
        ids: ids.take(256).collect(),
        pending: HashSet::new(),
        next: 0,
        after: now,
        deadline: now + Duration::from_secs(6),
    });
    if now >= query.deadline || (query.next == query.ids.len() && query.pending.is_empty()) {
        return true;
    }
    if now >= query.after && query.next < query.ids.len() {
        let end = (query.next + 8).min(query.ids.len());
        for &id in &query.ids[query.next..end] {
            let Some(i) = app.world.objects.index_of_uuid(&id) else { continue };
            if !allowed(app, i) {
                continue;
            }
            let Some(o) = app.world.objects.get(i) else { continue };
            query.pending.insert(id);
            app.mcp.queries.extend(app.build.prim_properties_query(&app.world, o.key));
        }
        query.next = end;
        query.after = now + Duration::from_millis(100);
    }
    false
}

pub(super) fn point(app: &App, xyz: [f32; 3]) -> Result<Vec3, String> {
    let p = Vec3::from_array(xyz);
    let region = app.world.main().ok_or("no_region")?;
    if !p.is_finite() || p.x < 0.0 || p.y < 0.0 || p.x >= region.heightmap.size_x as f32 || p.y >= region.heightmap.size_y as f32 {
        return Err("invalid_region_position".into());
    }
    Ok(p)
}

pub(super) fn locked(app: &App, idx: usize) -> bool {
    let world = &app.world;
    let selected = app.build.selection.iter().filter_map(|key| world.objects.index_of(key));
    let scripts = app
        .script_editors
        .documents
        .iter()
        .filter_map(|doc| world.objects.index_of_uuid(&doc.target.object));
    let notes = app
        .task_notecards
        .keys()
        .filter_map(|(object, _)| world.objects.index_of_uuid(object));
    overlaps(world, idx, selected.chain(scripts).chain(notes))
}

fn overlaps(world: &crate::world::World, idx: usize, mut editing: impl Iterator<Item = usize>) -> bool {
    let root = build::root_of(world, idx);
    editing.any(|i| build::root_of(world, i) == root)
}

pub(super) fn space(w: &crate::world::World, idx: usize) -> &'static str {
    match build::select_type(w, idx) {
        SelectType::World => "region",
        SelectType::Attachment => "attachment",
        SelectType::Hud => "hud",
    }
}

fn allowed(app: &App, idx: usize) -> bool {
    let w = &app.world;
    w.objects.get(idx).is_some_and(|o| {
        !o.is_avatar()
            && !o.full_id.is_nil()
            && Some(o.key.region) == w.main_region
            && !o.is_client_preview()
            && (app.mcp.hud_access || !w.objects.worn_on_hud(idx))
            && !w.rlva_locked_attachment(idx)
            && build::selectable(w, idx)
            && app.build.can_modify(w, idx)
    })
}

pub(super) fn readable(app: &App, id: Uuid) -> Result<usize, String> {
    let idx = app.world.objects.index_of_uuid(&id).ok_or("unknown_object")?;
    if !allowed(app, idx) {
        return Err("modify_denied".into());
    }
    Ok(idx)
}

pub(super) fn editable(app: &App, id: Uuid) -> Result<usize, String> {
    let idx = readable(app, id)?;
    if locked(app, idx) {
        return Err("user_editing_linkset".into());
    }
    Ok(idx)
}

fn inventory(app: &App, query: &str, kind: Option<&str>, offset: usize) -> Result<Step, String> {
    let wardrobe = kind.filter(|k| matches!(*k, "clothing" | "attachment" | "shape"));
    let filter = match kind {
        None | Some("clothing" | "attachment" | "shape") => None,
        Some("texture") => Some(0),
        Some("sound") => Some(1),
        Some("animation") => Some(20),
        Some("object") => Some(6),
        Some("notecard") => Some(7),
        Some("mesh") => Some(49),
        Some("script") => Some(10),
        Some("material") => Some(57),
        _ => return Err("invalid_inventory_kind".into()),
    };
    if query.len() > 256 || app.world.rlva.has("showinv") {
        return Err("inventory_query_refused".into());
    }
    let query = query.to_lowercase();
    let inv = &app.world.inventory;
    let view = worn::View::new(app);
    let mut rows: Vec<_> = inv
        .items
        .values()
        .filter(|entry| filter.is_none_or(|kind| kind == entry.asset_type))
        .filter_map(|entry| {
            let original = if entry.asset_type == 24 {
                inv.items.get(&entry.asset_id).and_then(|item| {
                    if item.asset_type == 24 {
                        inv.items.get(&actions::original(inv, entry.id)?)
                    } else {
                        Some(item)
                    }
                })
            } else {
                Some(entry)
            };
            let item = original.unwrap_or(entry);
            if wardrobe.is_some_and(|kind| !worn::matches_kind(item, kind))
                || !view.visible(item)
                || (!query.is_empty()
                    && !entry.name.to_lowercase().contains(&query)
                    && !(wardrobe.is_some() && item.id != entry.id && item.name.to_lowercase().contains(&query)))
            {
                return None;
            }
            Some((entry, item))
        })
        .collect();
    let total = rows.len();
    // Stable pagination without sorting a large inventory on the UI thread.
    let start = offset.min(total);
    if start > 0 && start < total {
        rows.select_nth_unstable_by_key(start, |(entry, _)| entry.id);
    }
    let page = &mut rows[start..];
    if page.len() > 50 {
        page.select_nth_unstable_by_key(50, |(entry, _)| entry.id);
    }
    let len = page.len().min(50);
    page[..len].sort_unstable_by_key(|(entry, _)| entry.id);
    let items: Vec<Value> = page[..len]
        .iter()
        .map(|&(entry, item)| {
            if wardrobe.is_some() {
                let mut row = view.describe(item, entry.id);
                row["entry_name"] = json!(entry.name);
                row["entry_folder"] = json!(entry.parent);
                return row;
            }
            if matches!(entry.asset_type, 5 | 6 | 13) {
                return view.describe(entry, entry.id);
            }
            json!({"item":entry.id,"name":entry.name,"type":entry.asset_type,"folder":entry.parent,
            "next_owner":super::creator::permissions(entry.next_owner_mask)})
        })
        .collect();
    let next = start + len;
    Ok(Step::Finish(
        json!({"ok":true,"items":items,"loaded_only":true,"total":total,"offset":offset,
        "next_offset":(next < total).then_some(next)}),
    ))
}

fn nearby(app: &mut App, radius: f32, offset: usize, lookup: &mut Option<Lookup>) -> Result<Step, String> {
    if !(1.0..=512.0).contains(&radius) {
        return Err("invalid_radius".into());
    }
    let w = &app.world;
    let ids: Vec<_> = w
        .objects
        .iter()
        .filter(|(_, o)| {
            if o.parent_id == 0 {
                o.position.distance(w.agent.position) <= radius
            } else {
                w.objects
                    .parent_of(o)
                    .and_then(|parent| w.objects.get(parent))
                    .is_some_and(|avatar| avatar.is_avatar() && avatar.full_id == w.agent_id)
            }
        })
        .filter(|(i, _)| allowed(app, *i))
        .skip(offset)
        .take(50)
        .map(|(_, o)| o.full_id)
        .collect();
    if !names(app, lookup, ids.iter().copied()) {
        return Ok(Step::Wait);
    }
    let w = &app.world;
    let objects: Vec<_> = ids
        .iter()
        .filter_map(|id| {
            let i = w.objects.index_of_uuid(id)?;
            let o = w.objects.get(i)?;
            Some(json!({"object":o.full_id,"name":name(app,*id),
            "space":space(w,i),"position":o.position.to_array(),"user_editing":locked(app,i)}))
        })
        .collect();
    Ok(Step::Finish(
        json!({"ok":true,"objects":objects,"names_complete":ids.iter().all(|id|name(app,*id).is_some()),
            "names_fresh":lookup.as_ref().is_some_and(|q| q.pending.is_empty() && q.next == q.ids.len())}),
    ))
}

fn inspect(app: &App, id: Uuid, fresh: bool) -> Result<Step, String> {
    let idx = app
        .world
        .objects
        .index_of_uuid(&id)
        .filter(|&i| allowed(app, i))
        .ok_or("unknown_or_denied")?;
    let w = &app.world;
    let o = w.objects.get(idx).ok_or("unknown_object")?;
    let root = build::root_of(w, idx);
    let members: Vec<_> = build::family(w, root)
        .into_iter()
        .filter_map(|i| w.objects.get(i))
        .filter(|p| !p.is_avatar())
        .map(|p| p.full_id)
        .collect();
    let (pos, rot) = build::worn_edit_values(w, idx)
        .or_else(|| crate::scene::Scene::object_transform(w, idx, std::time::Instant::now(), 0).map(|(p, r, _)| (p, r)))
        .ok_or("object_not_ready")?;
    let mesh = o.visual_volume().sculpt.filter(|s| s.is_mesh());
    let now = Instant::now();
    let links: Vec<_> = members
        .iter()
        .enumerate()
        .map(|(n, id)| {
            let idx = w.objects.index_of_uuid(id)?;
            let part = w.objects.get(idx)?;
            let transform =
                build::worn_edit_values(w, idx).or_else(|| crate::scene::Scene::object_transform(w, idx, now, 0).map(|(p, r, _)| (p, r)));
            Some(json!({
                "link":if members.len()==1{0}else{n+1},"object":id,"name":name(app,*id),
                "position":transform.map(|(p,_)|p.to_array()),"rotation":transform.map(|(_,r)|r.to_array()),
                "scale":part.scale.to_array(),"space":space(w,idx),
                "next_owner":app.build.props.get(id).map(|p| super::creator::permissions(p.next_owner_mask))
            }))
        })
        .collect();
    let faces = match mesh {
        Some(m) => app.scene.meshes.face_count(&m.texture),
        None => Some(app.build.num_faces(w, idx)),
    };
    Ok(Step::Finish(json!({
        "ok":true,"object":id,"root":w.objects.get(root).map(|p| p.full_id),"space":space(w,idx),
        "name":name(app,id),"links":links,"names_complete":members.iter().all(|id|name(app,*id).is_some()),"names_fresh":fresh,
        "next_owner":app.build.props.get(&id).map(|p| super::creator::permissions(p.next_owner_mask)),
        "user_editing":locked(app,idx),"members":members,"position":pos.to_array(),"rotation":rot.to_array(),
        "scale":o.scale.to_array(),"faces":faces,"mesh":mesh.is_some(),"modify":app.build.can_modify(w, idx)
    })))
}

pub(super) fn individual(app: &App, idx: usize, linked: bool) -> Result<Box<BuildTool>, String> {
    let mut tool = Box::<BuildTool>::default();
    let key = app.world.objects.get(idx).ok_or("unknown_object")?.key;
    tool.selection_linked = linked;
    tool.selection.push(key);
    Ok(tool)
}

pub(super) fn flush(app: &mut App, tool: &mut BuildTool) {
    for cmd in tool.out.drain(..) {
        app.send(cmd);
    }
}

fn apply(
    app: &mut App,
    id: Uuid,
    item: Uuid,
    face: u8,
    kind: Surface,
    check: &mut super::materials::Check,
    verify: bool,
) -> Result<Step, String> {
    if check.expected.is_some() {
        return check.poll(app, id, face, kind);
    }
    let idx = if verify { readable(app, id)? } else { editable(app, id)? };
    let mut tool = individual(app, idx, true)?;
    tool.refresh_selection_face_counts(&app.world, |id| app.scene.meshes.face_count(id));
    if !tool.face_count_known(&app.world, idx) {
        return Ok(Step::Wait);
    }
    let o = app.world.objects.get(idx).ok_or("unknown_object")?;
    if usize::from(face) >= tool.num_faces(&app.world, idx) {
        return Err("invalid_face".into());
    }
    let Some(tf) = o.te.as_deref().and_then(|te| te.faces.get(usize::from(face))) else {
        return Ok(Step::Wait);
    };
    let inv = &app.world.inventory;
    let item = actions::original(inv, item)
        .and_then(|key| inv.items.get(&key))
        .ok_or("unknown_item")?;
    let compatible = match kind {
        Surface::Texture => actions::texture_asset(inv, item.id).is_some(),
        Surface::Material => item.asset_type == 57,
    };
    if !compatible || item.asset_id.is_nil() {
        return Err("wrong_or_unavailable_inventory_asset".into());
    }
    if verify {
        check.expected = Some((item.id, item.asset_id, false));
        check.read.begin(id, &[]);
        return Ok(Step::Wait);
    }
    if build::texture_copy::requires_contents(inv, item, app.world.agent_id) {
        return Err("item_requires_interactive_transfer".into());
    }
    let (item, asset) = (item.id, item.asset_id);
    let unchanged = matches!(kind, Surface::Texture) && tf.texture == asset;
    tool.faces.insert(o.key, vec![face]);
    if tool.sel_te(&app.world) != [(idx, face)] {
        return Err("face_selection_changed".into());
    }
    tool.admit_item(&mut app.world, item, &[idx])?;
    let first = app.build.out.len();
    match kind {
        Surface::Texture => tool.edit_faces(&mut app.world, |tf, _, _| tf.texture = asset),
        Surface::Material => app.build.gltf_update(
            &mut app.world,
            vec![GltfUpdate {
                object: idx,
                face,
                asset: Some(asset),
                over: None,
            }],
        ),
    }
    check.expected = Some((item, asset, !unchanged));
    check.read.begin(id, &app.build.out[first..]);
    flush(app, &mut tool);
    if matches!(kind, Surface::Material) {
        // Keep capability tags in the viewer's shared reply table.
        app.flush_build();
    }
    Ok(Step::Wait)
}

fn transform(
    app: &mut App,
    id: Uuid,
    position: Option<[f32; 3]>,
    rotation: Option<[f32; 4]>,
    scale: Option<[f32; 3]>,
) -> Result<Step, String> {
    let idx = editable(app, id)?;
    let child = idx != build::root_of(&app.world, idx);
    let position = if build::select_type(&app.world, idx) == SelectType::World {
        position.map(|p| point(app, p)).transpose()?
    } else {
        let local = position.map(Vec3::from_array);
        if local.is_some_and(|p| !p.is_finite() || p.length() > 64.0) {
            return Err("invalid_attachment_position".into());
        }
        local
    };
    let scale = scale.map(Vec3::from_array);
    let rotation = rotation.map(Quat::from_array);
    if position.is_none() && scale.is_none() && rotation.is_none() {
        return Err("empty_transform".into());
    }
    if scale.is_some_and(|s| !s.is_finite() || app.world.prim_limits().clamp3(s) != s)
        || rotation.is_some_and(|q| !q.is_finite() || !q.length_squared().is_finite() || q.length_squared() < 1e-10)
    {
        return Err("invalid_scale_or_rotation".into());
    }
    let mode = if scale.is_some() { EditMode::Stretch } else { EditMode::Move };
    if !build::can_transform(&app.world, idx, child, mode) {
        return Err("transform_denied".into());
    }
    let mut tool = individual(app, idx, child)?;
    let mut settings = app.settings.build.clone();
    settings.edit_linked = child;
    tool.set_transform(&mut app.world, &settings, position, scale, rotation.map(|q| q.normalize()), true);
    let sent = tool.out.iter().any(|c| matches!(c, NetCommand::Build(BuildCmd::Transform { .. })));
    flush(app, &mut tool);
    if !sent {
        return Err("transform_refused".into());
    }
    Ok(Step::Finish(json!({"ok":true,"object":id,"submitted":true})))
}

impl Edit {
    pub(super) fn new(action: Action) -> Self {
        Self {
            action,
            tool: None,
            linked: false,
            check: Default::default(),
            swap: Default::default(),
            rez_target: None,
            rez_surface: None,
            rez_feedback: None,
            before: None,
            lookup: None,
            interaction: None,
        }
    }

    pub(super) fn release(&mut self, app: &mut App) {
        self.swap.release(app);
        if let Some(mut tool) = self.tool.take() {
            // A human may have selected an object during a link operation.
            tool.selection
                .retain(|key| app.world.objects.index_of(key).is_some_and(|i| !locked(app, i)));
            tool.deselect_all(&app.world);
            flush(app, &mut tool);
        }
    }

    pub(super) fn poll(&mut self, app: &mut App, session: Uuid) -> Result<Step, String> {
        match &self.action {
            Action::ReplaceMesh { .. } => self.swap.poll(app, &self.action, &mut self.check.read),
            Action::Controls { keys, duration_ms } => super::controls::set(app, session, keys, *duration_ms),
            Action::HudElements { offset } => super::hud::elements(app, *offset),
            Action::HudClick { x, y, expected, dry_run } => super::hud::click(app, *x, *y, *expected, *dry_run),
            Action::ScriptErrors { object } => {
                let idx = app
                    .world
                    .objects
                    .index_of_uuid(object)
                    .filter(|&i| allowed(app, i))
                    .ok_or("unknown_or_denied")?;
                let id = app.world.objects.get(idx).ok_or("unknown_object")?.full_id;
                let errors: Vec<_> = app
                    .world
                    .script_debug
                    .lines
                    .iter()
                    .rev()
                    .filter(|line| {
                        line.time >= app.mcp.started
                            && line.source == id
                            && matches!(line.kind, crate::world::ChatKind::Object(aurora_net::ChatType::Debug))
                    })
                    .take(25)
                    .map(|line| &line.text)
                    .collect();
                Ok(Step::Finish(json!({"ok":true,"object":object,"errors":errors})))
            }
            Action::Nearby { radius, offset } => nearby(app, radius.unwrap_or(64.0), offset.unwrap_or(0), &mut self.lookup),
            Action::Folders { query, offset } => super::operations::folders(app, query.clone().unwrap_or_default(), offset.unwrap_or(0)),
            Action::Inventory { query, kind, offset } => {
                inventory(app, query.as_deref().unwrap_or(""), kind.as_deref(), offset.unwrap_or(0))
            }
            Action::Inspect { object } => {
                let i = app
                    .world
                    .objects
                    .index_of_uuid(object)
                    .filter(|&i| allowed(app, i))
                    .ok_or("unknown_or_denied")?;
                let ids: Vec<_> = build::family(&app.world, build::root_of(&app.world, i))
                    .into_iter()
                    .filter_map(|i| app.world.objects.get(i))
                    .filter(|o| !o.is_avatar())
                    .map(|o| o.full_id)
                    .collect();
                if !names(app, &mut self.lookup, ids.into_iter()) {
                    return Ok(Step::Wait);
                }
                inspect(
                    app,
                    *object,
                    self.lookup.as_ref().is_some_and(|q| q.pending.is_empty() && q.next == q.ids.len()),
                )
            }
            Action::Apply { object, item, face, kind } => apply(app, *object, *item, *face, *kind, &mut self.check, false),
            Action::VerifyMaterial { object, item, face, kind } => apply(app, *object, *item, *face, *kind, &mut self.check, true),
            Action::Transform {
                object,
                position,
                rotation,
                scale,
            } => transform(app, *object, *position, *rotation, *scale),
            Action::Rez { item, position, rez_path } => {
                if app.build.creation_pending() {
                    return Err("user_rezzing_check_world".into());
                }
                let target = match self.rez_target {
                    Some(p) => p,
                    None => *self.rez_target.insert(position.resolve(app)?),
                };
                let path = if matches!(position, Placement::Forward { .. }) {
                    RezPath::Vertical
                } else {
                    *rez_path
                };
                if let Some(before) = &self.before {
                    let mut created = app
                        .world
                        .objects
                        .iter()
                        .filter(|(_, o)| {
                            Some(o.key.region) == app.world.main_region
                                && o.parent_id == 0
                                && o.update_flags & build::FLAGS_CREATE_SELECTED != 0
                                && !before.contains(&o.full_id)
                        })
                        .map(|(_, o)| (o.full_id, o.position));
                    let candidate = created.next();
                    if let Some(receipt) = self.rez_feedback.as_mut() {
                        if app.demo
                            && let Some((_, message)) = app
                                .world
                                .recent_alerts
                                .iter()
                                .find(|(n, text)| *n > receipt.alert && receipt.matches(text))
                        {
                            receipt.record(message);
                        }
                        if let Some(message) = &receipt.message {
                            return Ok(Step::Finish(
                                json!({"ok":false,"error":if candidate.is_some() { "ambiguous_rez_check_world" } else { "rez_refused" },
                                    "candidate_object":candidate.map(|(id,_)|id),
                                    "simulator_message":message,"untrusted":true,"item":item,
                                    "rez_path":path,"target":target.to_array(),"surface":self.rez_surface.map(RezSurface::detail),"check_world":true,
                                    "correlation":"pending_rez","request_id_confirmed":false
                                }),
                            ));
                        }
                    }
                    let Some((id, pos)) = candidate else { return Ok(Step::Wait) };
                    if created.next().is_some() || pos.distance(target) > MAX_REZ_DROP {
                        return Err("ambiguous_rez_check_world".into());
                    }
                    let Step::Finish(mut result) = inspect(app, id, false)? else {
                        return Ok(Step::Wait);
                    };
                    result["candidate"] = json!(true);
                    result["rez_path"] = json!(path);
                    result["surface"] = json!(self.rez_surface.map(RezSurface::detail));
                    result["target"] = json!(target.to_array());
                    result["position_error_mm"] = json!(pos.distance(target) * 1000.0);
                    return Ok(Step::Finish(result));
                }
                let inv = &app.world.inventory;
                let key = actions::original(inv, *item).ok_or("unknown_item")?;
                let item = inv.items.get(&key).ok_or("unknown_item")?;
                if item.asset_type != 6 || !build::contents_drop::copyable(item, app.world.agent_id) || !app.world.rlva_can_rez(None) {
                    return Err("copyable_object_and_rez_permission_required".into());
                }
                let Some(surface) = RezSurface::find(&app.world, &app.scene, target, 0.0) else {
                    return Ok(RezSurface::missing(target));
                };
                let support = surface
                    .object
                    .map(|id| app.world.objects.index_of_uuid(&id).ok_or("rez-no-surface"))
                    .transpose()?;
                let command = crate::app::inventory_drag::mcp_rez(
                    &app.world,
                    key,
                    path.origin(target, || app.camera.position),
                    (surface.point, support),
                    app.settings.build.rez_under_land_group,
                )?;
                self.rez_surface = Some(surface);
                self.before = Some(app.world.objects.iter().map(|(_, o)| o.full_id).collect());
                self.rez_feedback = Some(RezFeedback::new(&app.world, item.name.clone()));
                Ok(Step::send(NetCommand::Build(command)))
            }
            Action::Link { objects } => {
                if objects.len() < 2 || objects.len() > 256 || objects.iter().collect::<HashSet<_>>().len() != objects.len() {
                    return Err("distinct_roots_required".into());
                }
                let ids = objects.iter().map(|&id| editable(app, id)).collect::<Result<Vec<_>, _>>()?;
                if self.linked {
                    return if ids.iter().all(|&idx| build::root_of(&app.world, idx) == ids[0]) {
                        Ok(Step::Finish(json!({"ok":true,"root":objects[0],"linked":objects})))
                    } else {
                        Ok(Step::Wait)
                    };
                }
                if ids
                    .iter()
                    .any(|&i| i != build::root_of(&app.world, i) || build::select_type(&app.world, i) != SelectType::World)
                {
                    return Err("modifiable_roots_required".into());
                }
                let Some(tool) = &mut self.tool else {
                    let mut tool = Box::<BuildTool>::default();
                    if !tool.select_many(&mut app.world, &app.settings.build, &ids) || tool.selection.len() != ids.len() {
                        return Err("selection_refused".into());
                    }
                    self.tool = Some(tool);
                    return Ok(Step::Wait);
                };
                if !tool
                    .selection
                    .iter()
                    .zip(&ids)
                    .all(|(key, &i)| app.world.objects.index_of(key) == Some(i))
                {
                    return Err("object_changed".into());
                }
                tool.refresh_link_geometry(&app.world, &app.scene);
                if !tool.can_link(&app.world) {
                    return Ok(Step::Wait);
                }
                tool.link(&mut app.world);
                self.linked = tool.out.iter().any(|c| matches!(c, NetCommand::Build(BuildCmd::Link { .. })));
                if !self.linked {
                    return Err("link_refused".into());
                }
                Ok(Step::Wait)
            }
            other => super::interact::poll(app, other, &mut self.interaction, session),
        }
    }
}

impl App {
    pub(in crate::app) fn mcp_rez_feedback(&mut self, sent: Instant, event: &aurora_net::NetEvent) {
        let receipt = match self.mcp.job.as_mut().map(|job| &mut job.work) {
            Some(Work::Object(edit)) => edit.rez_feedback.as_mut(),
            Some(Work::WorldEdit(edit)) => edit.rez_feedback(),
            _ => None,
        };
        if let Some(receipt) = receipt {
            let same_region = matches!(event, aurora_net::NetEvent::Chat(c) if c.region.is_some() && c.region == self.world.main_region);
            receipt.event(sent, event, same_region);
        }
    }

    pub(in crate::app) fn mcp_link_props(&mut self, props: &[aurora_net::build::ObjectProps]) {
        if let Some(Work::WorldEdit(edit)) = self.mcp.job.as_mut().map(|j| &mut j.work) {
            edit.properties(props);
        }
        if let Some(Work::Creator(change)) = self.mcp.job.as_mut().map(|job| &mut job.work) {
            change.properties(props);
        }
        if let Some(Work::Object(edit)) = self.mcp.job.as_mut().map(|job| &mut job.work) {
            if let Some(query) = &mut edit.lookup {
                for p in props.iter().filter(|p| p.full) {
                    query.pending.remove(&p.object_id);
                }
            }
            if let Some(tool) = &mut edit.tool {
                tool.merge_properties(props.to_vec());
            }
        }
    }

    pub(super) fn mcp_flush_link(&mut self) {
        let Some(Work::Object(edit)) = self.mcp.job.as_mut().map(|job| &mut job.work) else {
            return;
        };
        let Some(tool) = &mut edit.tool else { return };
        for cmd in std::mem::take(&mut tool.out) {
            self.send(cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_a_child_locks_the_root_and_siblings_but_not_other_objects() {
        let mut w = crate::world::World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        for event in crate::demo::events().into_iter().chain(crate::demo::hud::events()) {
            w.apply(event);
        }
        let root = w.objects.index_of_uuid(&crate::demo::hud::object(31, false).full_id).unwrap();
        let child = build::family(&w, root)[1];
        let avatar = w.objects.index_of_uuid(&w.agent_id).unwrap();
        assert!(overlaps(&w, root, [child].into_iter()));
        assert!(overlaps(&w, child, [root].into_iter()));
        assert!(!overlaps(&w, avatar, [child].into_iter()));
        assert!(!overlaps(&w, child, std::iter::empty()));
    }
}
