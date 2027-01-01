//! The agent stages a replacement before the guided operation. Require a
//! second, independent read of the resulting linkset before resuming scripts.
//! Keep IDs and property masks in memory. Never expose asset IDs in a report.

use super::{BuildCmd, BuildTool, Job, NetCommand, Stage, TaskItem, Uuid, World, perm};
use aurora_net::build::ObjectProps;
use std::collections::HashMap;

#[derive(Debug, Default)]
pub(super) struct Audit {
    before: Vec<Before>,
    appearance: Option<Result<(), &'static str>>,
    failed: Option<&'static str>,
    pub(super) untracked_items: bool,
    pub(super) restored: bool,
}

#[derive(Debug)]
struct Before {
    id: Uuid,
    rights: Rights,
    items: HashMap<Uuid, TaskItem>,
    generation: Option<u64>,
    serial: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct Rights {
    owner: Uuid,
    group: Option<Uuid>,
    masks: [u32; 5],
}

impl From<&ObjectProps> for Rights {
    fn from(p: &ObjectProps) -> Self {
        let relevant = perm::MODIFY | perm::COPY | perm::TRANSFER | perm::MOVE;
        Self {
            owner: p.owner_id,
            group: (p.group_mask & relevant != 0).then_some(p.group_id),
            masks: [p.base_mask, p.owner_mask, p.next_owner_mask, p.everyone_mask, p.group_mask].map(|mask| mask & relevant),
        }
    }
}

// Copied inventory receives new item and parent IDs. Group, sale and creation
// metadata can also be assigned by the region. Compare the simulator's actual
// inventory identity, visible asset, and granted permissions, never names alone.
fn same_item(old: &TaskItem, new: &TaskItem) -> bool {
    !new.is_folder
        && old.name == new.name
        && old.description == new.description
        && old.asset_type == new.asset_type
        && old.inv_type == new.inv_type
        && old.creator_id == new.creator_id
        && old.owner_id == new.owner_id
        && old.group_owned == new.group_owned
        && (old.group_mask == 0 || old.group_id == new.group_id)
        && old.base_mask == new.base_mask
        && old.owner_mask == new.owner_mask
        && old.next_owner_mask == new.next_owner_mask
        && old.group_mask == new.group_mask
        && old.everyone_mask == new.everyone_mask
        && old.asset_id == new.asset_id
}

impl Job {
    pub(crate) fn audit_pending(&self) -> bool {
        self.stage == Stage::Audit && !self.recovering && self.audit.appearance.is_none()
    }

    pub(crate) fn confirm_appearance(&mut self, result: Result<(), &'static str>) {
        if self.audit_pending() {
            self.audit.appearance = Some(result);
        }
    }

    pub(crate) fn audit_failure(&self) -> Option<&'static str> {
        self.audit.failed
    }

    pub(crate) fn backup_folder(&self) -> Option<Uuid> {
        self.folder
    }

    pub(crate) fn rollback_status(&self) -> &'static str {
        if self.stage == Stage::Failed && self.approved && !self.audit.restored {
            "incomplete"
        } else if !self.approved || !self.recovering {
            "not_needed"
        } else if !self.audit.restored {
            "in_progress"
        } else if self.mutated {
            "linkset_restored"
        } else {
            "stopped_before_unlink"
        }
    }

    fn mismatch(&mut self, reason: &'static str) -> String {
        self.audit.failed.get_or_insert(reason);
        aurora_i18n::tr!("replace-changed").into()
    }

    pub(super) fn capture_audit(&mut self, tool: &BuildTool) -> Result<(), String> {
        let mut before = Vec::new();
        for p in self.all() {
            let props = tool
                .props
                .get(&p.id)
                .ok_or_else(|| aurora_i18n::tr!("replace-missing").to_owned())?;
            let inv = tool
                .contents
                .objects
                .get(&p.id)
                .ok_or_else(|| aurora_i18n::tr!("replace-missing").to_owned())?;
            before.push(Before {
                id: p.id,
                rights: Rights::from(props),
                items: inv
                    .items
                    .iter()
                    .filter(|item| !item.is_folder)
                    .map(|item| (item.item_id, item.clone()))
                    .collect(),
                generation: None,
                serial: 0,
            });
        }
        // Matching rights must be supplied by the owner. Do not silently
        // grant permissions to make a different replacement fit.
        if before.get(self.number - 1).map(|part| &part.rights) != before.last().map(|part| &part.rights) {
            self.audit.failed = Some("replacement_permissions_differ");
            return Err(aurora_i18n::tr!("replace-incompatible-rights").into());
        }
        self.audit.before = before;
        Ok(())
    }

    pub(super) fn before_resume(&self) -> Stage {
        if self.approved && !self.audit.before.is_empty() {
            Stage::Audit
        } else {
            Stage::RestoreScripts
        }
    }

    fn request_audit(&mut self, tool: &mut BuildTool, world: &World) -> Result<(), String> {
        let handle = self.handle();
        let mut local_ids = Vec::new();
        for part in &mut self.audit.before {
            let o = world
                .objects
                .index_of_uuid(&part.id)
                .and_then(|idx| world.objects.get(idx))
                .ok_or_else(|| aurora_i18n::tr!("replace-missing").to_owned())?;
            local_ids.push(o.key.local_id);
            part.serial = o.full_update_serial;
            part.generation = tool.contents.objects.get(&part.id).map(|inv| inv.generation);
            tool.props.remove(&part.id);
            Self::request_list(tool, world, part.id);
        }
        for ids in local_ids.chunks(255) {
            tool.send(BuildCmd::Select {
                handle,
                local_ids: ids.to_vec(),
            });
            tool.out.push(NetCommand::RequestObjects {
                handle,
                local_ids: ids.to_vec(),
            });
        }
        Ok(())
    }

    fn inventory_matches(&self, part: &Before, actual: &[TaskItem]) -> bool {
        let copies = !self.recovering && part.id == self.source;
        let count = part.items.len() + if copies { self.items.len() } else { 0 };
        let present: HashMap<_, _> = actual.iter().filter(|i| !i.is_folder).map(|i| (i.item_id, i)).collect();
        present.len() == count
            && part
                .items
                .iter()
                .all(|(id, old)| present.get(id).is_some_and(|new| same_item(old, new)))
            && (!copies
                || self.copied.len() == self.items.len()
                    && self
                        .copied
                        .iter()
                        .zip(&self.items)
                        .all(|(id, old)| present.get(id).is_some_and(|new| same_item(old, new))))
    }

    // A copied script can disappear between CopyIn and the post-link read.
    // The script engine cannot acknowledge stopping a non-existent item. Only
    // a successful, newer listing can take it out of the stop set. Never drop
    // a pre-existing script from the restoration list.
    pub(super) fn skip_missing_copies(&mut self, tool: &BuildTool) {
        let Some(before) = self
            .audit
            .before
            .iter()
            .find(|part| part.id == self.source)
            .and_then(|p| p.generation)
        else {
            return;
        };
        if let Some(inv) = tool.contents.objects.get(&self.source)
            && !inv.loading
            && inv.generation != before
        {
            self.scripts
                .retain(|s| !s.copied || inv.items.iter().any(|i| i.item_id == s.item && !i.is_folder));
        }
    }

    fn placement_matches(&self, world: &World) -> bool {
        let separate = if self.recovering { &self.replacement } else { &self.retired };
        self.topology(world, self.recovering)
            && separate.matches(world)
            && world
                .objects
                .index_of_uuid(&separate.id)
                .and_then(|i| world.objects.get(i))
                .is_some_and(|o| o.parent_id == 0 && world.objects.children_of(&o.key).is_empty())
            && self.members.iter().all(|p| {
                if !self.recovering && p.id == self.target {
                    self.placed(world)
                } else {
                    p.matches(world)
                }
            })
    }

    pub(super) fn audit_linkset(&mut self, tool: &mut BuildTool, world: &World, first: bool) -> Result<Option<Stage>, String> {
        if first {
            self.request_audit(tool, world)?;
        }
        if !self.recovering
            && let Some(Err(reason)) = self.audit.appearance
        {
            return Err(self.mismatch(reason));
        }
        for part in &self.audit.before {
            let Some(o) = world.objects.index_of_uuid(&part.id).and_then(|i| world.objects.get(i)) else {
                return Err(aurora_i18n::tr!("replace-missing").into());
            };
            let Some(props) = tool.props.get(&part.id).filter(|p| p.full) else {
                return Ok(None);
            };
            if part.rights != Rights::from(props) {
                return Err(self.mismatch("permissions_changed"));
            }
            let Some(inv) = tool.contents.objects.get(&part.id) else {
                return Ok(None);
            };
            if inv.loading || o.full_update_serial == part.serial {
                return Ok(None);
            }
            if Some(inv.generation) == part.generation {
                return Err(self.mismatch("inventory_refresh_unavailable"));
            }
            if !self.inventory_matches(part, &inv.items) {
                // Keep unknown items, including an unacknowledged copy. If
                // every original is intact, finish restoring paused scripts
                // before reporting that manual cleanup is still required.
                if self.recovering
                    && part.id == self.source
                    && part
                        .items
                        .iter()
                        .all(|(id, item)| inv.items.iter().any(|i| i.item_id == *id && same_item(item, i)))
                {
                    self.audit.untracked_items = true;
                    continue;
                }
                return Err(self.mismatch("contents_changed"));
            }
        }
        if !self.placement_matches(world) {
            return Err(self.mismatch("placement_changed"));
        }
        Ok((self.recovering || self.audit.appearance == Some(Ok(()))).then_some(Stage::RestoreScripts))
    }
}
