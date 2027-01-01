//! Inventory links identify clothing layers. An attachment's live root,
//! including its current point, is independent of its Current Outfit link.
use super::{App, Step, creator::permissions, wardrobe};
use crate::world::{World, appearance};
use aurora_net::{inventory::InvItem, outfits::OutfitLink};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const PAGE: usize = 50;

/// Match the native COF normalizer, including its stable ordering of ties.
fn ordered(links: &[OutfitLink], kind: u8, item: impl Fn(Uuid) -> Option<u8>) -> Vec<Uuid> {
    let mut layers: Vec<_> = links.iter().filter(|l| !l.folder && item(l.target) == Some(kind)).collect();
    layers.sort_by_cached_key(|l| appearance::layer_rank(l, u32::from(kind)));
    layers.into_iter().map(|l| l.target).collect()
}

fn layer_kind(item: &InvItem) -> Option<u8> {
    let kind = item.flags as u8;
    (item.asset_type == 5 && (4..=16).contains(&kind)).then_some(kind)
}

pub(super) fn layer_ids(app: &App, kind: u8) -> Vec<Uuid> {
    let inv = &app.world.inventory;
    let Some(cof) = appearance::cof(inv) else { return Vec::new() };
    ordered(&appearance::folder_links(inv, cof), kind, |id| {
        inv.items.get(&id).and_then(layer_kind)
    })
}

fn hud(w: &World, point: u8) -> bool {
    crate::scene::complexity::is_hud_point(point) || w.avatar_lib.attach_points.get(&point).is_some_and(|p| p.hud)
}

fn point_name(w: &World, point: u8) -> Option<&str> {
    w.avatar_lib
        .attach_names
        .get(&point)
        .map(|name| crate::ui::appearance::items::point_name(name))
}

pub(super) fn matches_kind(item: &InvItem, kind: &str) -> bool {
    match kind {
        "attachment" => item.asset_type == 6 && !appearance::coalesced(item),
        "clothing" => layer_kind(item).is_some(),
        "shape" => item.asset_type == 13 && item.flags as u8 == 0,
        _ => false,
    }
}

pub(super) struct View<'a> {
    app: &'a App,
    linked: HashSet<Uuid>,
    layers: HashMap<Uuid, usize>,
    live: Vec<usize>,
    roots: HashMap<Uuid, usize>,
    hidden: HashSet<Uuid>,
    complete: bool,
    busy: bool,
}

impl<'a> View<'a> {
    pub(super) fn new(app: &'a App) -> Self {
        let w = &app.world;
        let inv = &w.inventory;
        let cof = appearance::cof(inv);
        let links = cof.map(|folder| appearance::folder_links(inv, folder)).unwrap_or_default();
        let mut layers = HashMap::new();
        for kind in 4..=16 {
            let ids = ordered(&links, kind, |id| inv.items.get(&id).and_then(layer_kind));
            layers.extend(ids.into_iter().enumerate().map(|(i, id)| (id, i)));
        }
        let mut live = Vec::new();
        let mut roots = HashMap::new();
        let mut hidden = HashSet::new();
        if let Some(me) = w.objects.index_of_uuid(&w.agent_id).and_then(|i| w.objects.get(i)) {
            for &idx in w.objects.children_of(&me.key) {
                let Some(root) = w.objects.get(idx).filter(|o| !o.is_client_preview() && o.is_attachment()) else {
                    continue;
                };
                let item = root.attachment_item_id().filter(|id| !id.is_nil());
                if w.concealed(idx)
                    || (!app.mcp.hud_access && hud(w, root.attachment_point()))
                    || item.is_some_and(|id| id == app.bridge_runtime.item() || appearance::is_bridge(inv, id))
                {
                    hidden.extend(item);
                    continue;
                }
                live.push(idx);
                if let Some(id) = item {
                    roots.insert(id, idx);
                }
            }
        }
        Self {
            app,
            linked: links.iter().filter(|l| !l.folder).map(|l| l.target).collect(),
            layers,
            live,
            roots,
            hidden,
            complete: cof.is_some_and(|id| appearance::complete(inv, id)),
            busy: wardrobe::busy(app),
        }
    }

    pub(super) fn visible(&self, item: &InvItem) -> bool {
        // A live HUD may arrive before the target of its inventory link.
        if item.asset_type == 24 {
            return !self.hidden.contains(&item.asset_id);
        }
        item.asset_type != 6
            || (!self.hidden.contains(&item.id)
                && !appearance::is_bridge(&self.app.world.inventory, item.id)
                && (self.app.mcp.hud_access || self.roots.contains_key(&item.id) || !hud(&self.app.world, item.flags as u8)))
    }

    fn live_fields(&self, row: &mut Value, idx: usize) {
        let w = &self.app.world;
        let Some(root) = w.objects.get(idx) else { return };
        let point = root.attachment_point();
        let is_hud = hud(w, point);
        row["object"] = json!(root.full_id);
        row["user_editing"] = json!(row["user_editing"] == true || super::objects::locked(self.app, idx));
        row["point"] = json!(point);
        row["point_name"] = json!(point_name(w, point));
        row["hud"] = json!(is_hud);
        row["kind"] = json!(if is_hud { "hud" } else { "attachment" });
        row["complexity"] = json!((!is_hud).then(|| self.app.scene.attachment_complexity(w, idx).0));
    }

    pub(super) fn describe(&self, item: &InvItem, entry: Uuid) -> Value {
        self.describe_at(item, entry, self.roots.get(&item.id).copied())
    }

    fn describe_at(&self, item: &InvItem, entry: Uuid, live: Option<usize>) -> Value {
        let w = &self.app.world;
        let id = item.id;
        let linked = self.linked.contains(&id);
        let worn = if item.asset_type == 6 { live.is_some() } else { linked };
        let kind = item.flags as u8;
        let clothing = layer_kind(item).is_some();
        // Reuse exactly the dispatch preflight without submitting anything.
        // Add reports the default point. A chosen point may have other locks.
        let blocked = wardrobe::blocked(self.app, entry, worn);
        let mut row = json!({
            "item":id,"entry":entry,"name":item.name,"type":item.asset_type,"folder":item.parent,
            "linked":linked,"worn":worn,"user_editing":wardrobe::editing(self.app,id),"owner":permissions(item.owner_mask),"next_owner":permissions(item.next_owner_mask),
            "can_remove":worn && blocked.is_none(),"can_add":!worn && blocked.is_none(),"blocked_reason":blocked
        });
        if item.asset_type == 6 {
            if let Some(idx) = live {
                self.live_fields(&mut row, idx);
            } else {
                let is_hud = hud(w, kind);
                row["kind"] = json!(if is_hud { "hud" } else { "attachment" });
                row["hud"] = json!(is_hud);
                row["saved_point"] = json!(kind);
                row["saved_point_name"] = json!(point_name(w, kind));
            }
        } else {
            row["kind"] = json!(if clothing {
                "clothing"
            } else if kind == 0 {
                "shape"
            } else {
                "body_part"
            });
            row["wearable_type"] = json!(kind);
            row["wearable_name"] = json!(appearance::wearables().get(kind as usize));
            row["layer_index"] = json!(self.layers.get(&id));
        }
        row
    }
}

pub(super) fn list(app: &App, offset: usize) -> Result<Step, String> {
    let w = &app.world;
    if w.rlva.has("showinv") {
        return Err("restricted".into());
    }
    let view = View::new(app);
    let mut clothing: Vec<_> = view
        .linked
        .iter()
        .filter_map(|id| w.inventory.items.get(id))
        .filter(|it| matches!(it.asset_type, 5 | 13))
        .collect();
    clothing.sort_by_key(|it| (it.flags as u8, view.layers.get(&it.id).copied(), it.id));
    let mut live = view.live.clone();
    live.sort_by_key(|idx| w.objects.get(*idx).map(|o| (o.attachment_point(), o.full_id)));
    let total = clothing.len() + live.len();
    let layers = clothing.into_iter().map(|it| view.describe(it, it.id));
    let attachments = live.into_iter().filter_map(|idx| {
        let root = w.objects.get(idx)?;
        let id = root.attachment_item_id().filter(|id| !id.is_nil());
        if let Some(item) = id.and_then(|id| w.inventory.items.get(&id)).filter(|it| it.asset_type == 6) {
            return Some(view.describe_at(item, item.id, Some(idx)));
        }
        // A temporary attachment may use its object UUID as AttachItemID.
        // Never return that task UUID as an actionable inventory item.
        let item = id.filter(|id| *id != root.full_id);
        let name = app.build.props.get(&root.full_id).map(|p| &p.name);
        let mut row = json!({"item":item,"name":name,"type":6,"worn":true,"linked":item.is_some_and(|id|view.linked.contains(&id)),
            "blocked_reason":if id == Some(root.full_id) { "temporary_attachment" } else { "attachment_item_not_loaded" },
            "temporary":id == Some(root.full_id),"can_remove":false,"can_add":false});
        view.live_fields(&mut row, idx);
        Some(row)
    });
    let items: Vec<_> = layers.chain(attachments).skip(offset).take(PAGE).collect();
    let next = offset.saturating_add(items.len());
    Ok(Step::Finish(
        json!({"ok":true,"items":items,"offset":offset,"total":total,"next_offset":(next < total).then_some(next),
        "attachment_limit":w.attachment_limit(),"cof_complete":view.complete,"busy":view.busy,"hud_access":app.mcp.hud_access,"outfit_access":app.mcp.outfit_access,
        "avatar_complexity":app.scene.avatar_complexity.get(&w.agent_id)}),
    ))
}

pub(super) fn points(app: &App) -> Result<Step, String> {
    let w = &app.world;
    if w.rlva.has("showinv") {
        return Err("restricted".into());
    }
    let view = View::new(app);
    let mut ids: Vec<_> = w
        .avatar_lib
        .attach_points
        .keys()
        .copied()
        .filter(|&p| p != 0 && (app.mcp.hud_access || !hud(w, p)))
        .collect();
    ids.sort_unstable();
    let points: Vec<_> = ids
        .into_iter()
        .map(|point| {
            let count = view
                .live
                .iter()
                .filter(|&&idx| w.objects.get(idx).is_some_and(|o| o.attachment_point() == point))
                .count();
            json!({"point":point,"name":point_name(w,point),"hud":hud(w,point),"worn_count":count})
        })
        .collect();
    Ok(Step::Finish(
        json!({"ok":true,"points":points,"attachment_limit":w.attachment_limit(),"hud_access":app.mcp.hud_access}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_worn_layers_follow_the_cof_order_and_exclude_other_types() {
        let link = |id, name: &str, desc: &str| OutfitLink {
            target: Uuid::from_u128(id),
            name: name.into(),
            desc: desc.into(),
            folder: false,
            inv_type: 18,
        };
        let links = [
            link(1, "Outside", "@401"),
            link(2, "Pants", "@500"),
            link(3, "Z", ""),
            link(4, "Inside", "@400"),
            link(5, "A", "@500"),
            OutfitLink {
                folder: true,
                ..link(6, "Folder", "@400")
            },
        ];
        let ids = ordered(&links, 4, |id| Some(if id.as_u128() == 2 { 5 } else { 4 }));
        assert_eq!(ids, [4, 1, 5, 3].map(Uuid::from_u128));
    }

    #[test]
    fn mcp_worn_inventory_filters_distinguish_shapes_clothing_and_noncopy_objects() {
        let mut item = InvItem {
            asset_type: 13,
            flags: 0x100,
            ..Default::default()
        };
        assert!(matches_kind(&item, "shape"));
        item.flags = 1;
        assert!(!matches_kind(&item, "shape"));
        item.asset_type = 5;
        assert!(!matches_kind(&item, "clothing"));
        item.flags = 0x110;
        assert!(matches_kind(&item, "clothing"));
        item.asset_type = 6;
        item.flags = 35;
        assert!(matches_kind(&item, "attachment"));
        assert_eq!(permissions(item.owner_mask)["copy"], false);
        item.flags |= crate::ui::inventory::OBJECT_HAS_MULTIPLE_ITEMS;
        assert!(!matches_kind(&item, "attachment"));
    }
}
