use super::{
    clip, file_hash, make_text_room, separator, trim_trailing, NoPath, SearchIndex, Volume,
    VolumeId, BACKSLASH, DEAD, DIRECTORY, MAX_DEPTH, NONE, NON_UNICODE, NO_FILE, ODD_NAME,
    TRAILING_BACKSLASH, TRAILING_SLASH, UNPLACED,
};
use crate::{fold_eq, Entry, FileName, NameVisitor, PathRule};
use anyhow::Result;
use hashbrown::HashTable;
use std::collections::HashMap;

impl SearchIndex {
    pub fn add_volume(&mut self, root: &str, root_file: u64) -> VolumeId {
        let (trimmed, _) = trim_trailing(self.rule, root);
        let node = self.place_components(trimmed);
        self.parent_cache = None;
        let volume = match self.volumes.iter().position(|volume| volume.root == node) {
            Some(known) => VolumeId(known as u32),
            None => {
                self.volumes.push(Volume {
                    root: node,
                    root_text: root.into(),
                    backslash: self.rule == PathRule::Folded
                        && (root.contains('\\') || !root.contains('/')),
                    ids: HashTable::new(),
                });
                VolumeId(self.volumes.len() as u32 - 1)
            }
        };
        if self.nodes[node as usize].file != root_file {
            self.forget_file(node);
            if root_file != NO_FILE {
                self.attach(node, volume, root_file);
            }
        }
        volume
    }

    pub fn volume_at(&self, root: &str) -> Option<VolumeId> {
        let key = self.rule.key(root);
        self.volumes
            .iter()
            .position(|volume| self.rule.key(&volume.root_text) == key)
            .map(|at| VolumeId(at as u32))
    }

    pub fn file_count(&self, volume: VolumeId) -> usize {
        self.volumes
            .get(volume.0 as usize)
            .map_or(0, |volume| volume.ids.len())
    }

    pub fn knows_file(&self, volume: VolumeId, file: u64) -> bool {
        self.primary(volume, file)
            .is_some_and(|node| self.nodes[node as usize].flags & UNPLACED == 0)
    }

    pub fn name_count(&self, volume: VolumeId, file: u64) -> usize {
        let Some(first) = self.primary(volume, file) else {
            return 0;
        };
        if self.nodes[first as usize].flags & UNPLACED != 0 {
            return 0;
        }
        self.ring(first).count()
    }

    pub fn names_of(&self, volume: VolumeId, file: u64) -> Vec<FileName> {
        let Some(first) = self.primary(volume, file) else {
            return Vec::new();
        };
        self.ring(first)
            .filter_map(|node| self.name_at(volume, node))
            .map(|(parent, name, unicode)| FileName {
                parent,
                name: name.to_owned(),
                unicode,
            })
            .collect()
    }

    pub fn has_name(&self, volume: VolumeId, file: u64, parent: u64, name: &str) -> bool {
        file != NO_FILE
            && self
                .known_directory(volume, parent)
                .and_then(|parent| self.find_child(parent, name))
                .is_some_and(|node| {
                    self.nodes[node as usize].file == file && self.name_of(node) == clip(name)
                })
    }

    pub fn add_name(
        &mut self,
        volume: VolumeId,
        file: u64,
        parent: u64,
        name: &str,
        unicode: bool,
    ) -> bool {
        if file == NO_FILE || volume.0 as usize >= self.volumes.len() {
            return false;
        }
        let name = clip(name);
        let parent_node = self.directory_node(volume, parent);
        if let Some(first) = self.primary(volume, file) {
            if self.nodes[first as usize].flags & UNPLACED != 0 {
                self.move_node(first, parent_node, name, unicode, volume);
                return true;
            }
        }
        match self.find_child(parent_node, name) {
            Some(node) if self.nodes[node as usize].file == file => {
                let respelled = self.name_of(node) != name || self.is_unicode(node) != unicode;
                self.rename(node, name);
                self.set_unicode(node, unicode);
                respelled
            }
            Some(node) => {
                if self.nodes[node as usize].file != NO_FILE {
                    self.displace(node);
                }
                self.rename(node, name);
                self.set_unicode(node, unicode);
                self.attach(node, volume, file);
                true
            }
            None => {
                let backslash = self.volumes[volume.0 as usize].backslash;
                let node = self.add_child(parent_node, backslash, name);
                self.set_unicode(node, unicode);
                self.attach(node, volume, file);
                true
            }
        }
    }

    pub fn set_name(
        &mut self,
        volume: VolumeId,
        file: u64,
        parent: u64,
        name: &str,
        unicode: bool,
    ) -> bool {
        let Some(first) = self.primary(volume, file) else {
            return self.add_name(volume, file, parent, name, unicode);
        };
        let name = clip(name);
        let parent_node = self.directory_node(volume, parent);
        let record = &self.nodes[first as usize];
        if record.next_name == first
            && record.flags & UNPLACED == 0
            && record.parent == parent_node
            && self.name_of(first) == name
            && self.is_unicode(first) == unicode
        {
            return false;
        }
        let others: Vec<u32> = self.ring(first).skip(1).collect();
        for node in others {
            self.forget_file(node);
            self.prune(node);
        }
        self.move_node(first, parent_node, name, unicode, volume);
        true
    }

    pub fn remove_name(&mut self, volume: VolumeId, file: u64, parent: u64, name: &str) -> bool {
        let node = self
            .known_directory(volume, parent)
            .and_then(|parent| self.find_child(parent, name));
        match node {
            Some(node) if file != NO_FILE && self.nodes[node as usize].file == file => {
                self.forget_file(node);
                self.prune(node);
                true
            }
            _ => false,
        }
    }

    pub fn remove_file(&mut self, volume: VolumeId, file: u64) {
        let mut guard = self.nodes.len();
        while let Some(node) = self.primary(volume, file) {
            self.forget_file(node);
            self.prune(node);
            guard -= 1;
            if guard == 0 {
                break;
            }
        }
    }

    pub fn forget_volume(&mut self, volume: VolumeId) {
        let Some(known) = self.volumes.get_mut(volume.0 as usize) else {
            return;
        };
        let firsts: Vec<u32> = std::mem::take(&mut known.ids).into_iter().collect();
        let mut nodes = Vec::new();
        for first in firsts {
            nodes.extend(self.ring(first));
        }
        for &node in &nodes {
            let record = &mut self.nodes[node as usize];
            record.file = NO_FILE;
            record.next_name = NONE;
        }
        for node in nodes {
            self.prune(node);
        }
        self.displaced.retain(|&(owner, _)| owner != volume);
        self.parent_cache = None;
        self.maybe_compact();
    }

    pub fn file_path(&self, volume: VolumeId, file: u64) -> Result<String, NoPath> {
        let Some(known) = self.volumes.get(volume.0 as usize) else {
            return Err(NoPath::Broken);
        };
        let Some(node) = self.primary(volume, file) else {
            return Err(NoPath::Unknown(file));
        };
        if node == known.root {
            return Ok(known.root_text.to_string());
        }
        let mut chain = Vec::new();
        let mut current = node;
        while current != NONE {
            let record = &self.nodes[current as usize];
            if record.flags & UNPLACED != 0 {
                return Err(match record.file {
                    NO_FILE => NoPath::Broken,
                    unknown => NoPath::Unknown(unknown),
                });
            }
            if record.flags & NON_UNICODE != 0 {
                return Err(NoPath::NonUnicode);
            }
            if chain.len() >= MAX_DEPTH {
                return Err(NoPath::Broken);
            }
            chain.push(current);
            current = record.parent;
        }
        let mut path = String::new();
        for (position, &id) in chain.iter().rev().enumerate() {
            if position > 0 {
                path.push(separator(self.nodes[id as usize].flags));
            }
            path.push_str(self.name_of(id));
        }
        Ok(path)
    }

    pub fn place_file(&mut self, volume: VolumeId, file: u64, path: &str) {
        let Some(root) = self.volumes.get(volume.0 as usize).map(|known| known.root) else {
            return;
        };
        if file == NO_FILE {
            return;
        }
        let (trimmed, _) = trim_trailing(self.rule, path);
        let (parent, last) = match trimmed.rfind(self.rule.separators()) {
            None => (NONE, trimmed),
            Some(split) => (
                self.place_components(&trimmed[..split]),
                &trimmed[split + 1..],
            ),
        };
        self.parent_cache = None;
        if self.find_child(parent, last) == Some(root) {
            return;
        }
        let node = match self.primary(volume, file) {
            Some(node) => node,
            None => {
                let node = self.new_node(NONE, "", UNPLACED);
                self.attach(node, volume, file);
                node
            }
        };
        self.move_node(node, parent, last, true, volume);
    }

    pub fn insert_identified(&mut self, entry: Entry, volume: VolumeId, file: u64) -> bool {
        let node = self.insert_at(entry);
        if file == NO_FILE || volume.0 as usize >= self.volumes.len() {
            return false;
        }
        if self.nodes[node as usize].file == file {
            return false;
        }
        if self.nodes[node as usize].file != NO_FILE {
            self.displace(node);
        }
        let known = self.primary(volume, file);
        if let Some(first) = known {
            if self.nodes[first as usize].flags & UNPLACED != 0 {
                self.forget_file(first);
                self.absorb(first, node);
                self.attach(node, volume, file);
                return false;
            }
        }
        self.attach(node, volume, file);
        known.is_some()
    }

    pub fn clear_records_under(&mut self, files: &[(VolumeId, u64)]) {
        let roots: Vec<u32> = files
            .iter()
            .filter_map(|&(volume, file)| self.primary(volume, file))
            .collect();
        self.remove_under(roots);
        self.maybe_compact();
    }

    pub fn for_each_name(&self, volume: VolumeId, visit: &mut NameVisitor<'_>) {
        let Some(known) = self.volumes.get(volume.0 as usize) else {
            return;
        };
        let mut files: Vec<(u64, u32)> = known
            .ids
            .iter()
            .map(|&node| (self.nodes[node as usize].file, node))
            .collect();
        files.sort_unstable_by_key(|&(file, _)| file as i64);
        for (file, first) in files {
            for node in self.ring(first) {
                if let Some((parent, name, unicode)) = self.name_at(volume, node) {
                    visit(file, parent, name, unicode);
                }
            }
        }
    }

    pub fn add_names<'a>(
        &mut self,
        volume: VolumeId,
        count: usize,
        row: impl Fn(usize) -> (u64, u64, &'a str, bool),
    ) {
        const NEW: u8 = 0;
        const WAITING: u8 = 1;
        const DONE: u8 = 2;
        let mut first_row: HashMap<u64, u32> = HashMap::with_capacity(count);
        for index in 0..count {
            first_row.entry(row(index).0).or_insert(index as u32);
        }
        let mut state = vec![NEW; count];
        let mut pending = Vec::new();
        for start in 0..count {
            if state[start] != NEW {
                continue;
            }
            pending.push(start);
            while let Some(&index) = pending.last() {
                let (file, parent, name, unicode) = row(index);
                if state[index] == NEW {
                    state[index] = WAITING;
                    if self.known_directory(volume, parent).is_none() {
                        if let Some(&parent_row) = first_row.get(&parent) {
                            if state[parent_row as usize] == NEW {
                                pending.push(parent_row as usize);
                                continue;
                            }
                        }
                    }
                }
                self.add_name(volume, file, parent, name, unicode);
                state[index] = DONE;
                pending.pop();
            }
        }
    }

    pub fn take_displaced(&mut self) -> Vec<(VolumeId, u64)> {
        std::mem::take(&mut self.displaced)
    }

    fn primary(&self, volume: VolumeId, file: u64) -> Option<u32> {
        if file == NO_FILE {
            return None;
        }
        let nodes = &self.nodes;
        self.volumes
            .get(volume.0 as usize)?
            .ids
            .find(file_hash(&self.hasher, file), |&node| {
                nodes[node as usize].file == file
            })
            .copied()
    }

    fn ring(&self, first: u32) -> impl Iterator<Item = u32> + '_ {
        let mut next = Some(first);
        let mut steps = 0usize;
        std::iter::from_fn(move || {
            let node = next?;
            steps += 1;
            let following = self.nodes[node as usize].next_name;
            next = (following != first && following != NONE && steps <= self.nodes.len())
                .then_some(following);
            Some(node)
        })
    }

    fn name_at(&self, volume: VolumeId, node: u32) -> Option<(u64, &str, bool)> {
        let root = self.volumes[volume.0 as usize].root;
        let record = &self.nodes[node as usize];
        if node == root || record.flags & UNPLACED != 0 || record.parent == NONE {
            return None;
        }
        let parent = self.nodes[record.parent as usize].file;
        if parent == NO_FILE && record.parent != root {
            return None;
        }
        Some((parent, self.name_of(node), record.flags & NON_UNICODE == 0))
    }

    fn is_unicode(&self, node: u32) -> bool {
        self.nodes[node as usize].flags & NON_UNICODE == 0
    }

    fn set_unicode(&mut self, node: u32, unicode: bool) {
        let flags = &mut self.nodes[node as usize].flags;
        if unicode {
            *flags &= !NON_UNICODE;
        } else {
            *flags |= NON_UNICODE;
        }
    }

    fn known_directory(&self, volume: VolumeId, file: u64) -> Option<u32> {
        if file == NO_FILE {
            let root = self.volumes.get(volume.0 as usize)?.root;
            return (self.nodes[root as usize].file == NO_FILE).then_some(root);
        }
        self.primary(volume, file)
    }

    fn directory_node(&mut self, volume: VolumeId, file: u64) -> u32 {
        if let Some(node) = self.known_directory(volume, file) {
            return node;
        }
        let node = self.new_node(NONE, "", UNPLACED);
        if file != NO_FILE {
            self.attach(node, volume, file);
        }
        node
    }

    fn attach(&mut self, node: u32, volume: VolumeId, file: u64) {
        match self.primary(volume, file) {
            Some(first) => {
                let last = self.ring(first).last().unwrap_or(first);
                self.nodes[last as usize].next_name = node;
                self.nodes[node as usize].next_name = first;
            }
            None => {
                self.nodes[node as usize].next_name = node;
                let hash = file_hash(&self.hasher, file);
                let (nodes, hasher) = (&self.nodes, &self.hasher);
                self.volumes[volume.0 as usize]
                    .ids
                    .insert_unique(hash, node, |&id| file_hash(hasher, nodes[id as usize].file));
            }
        }
        self.nodes[node as usize].file = file;
    }

    pub(super) fn forget_file(&mut self, node: u32) {
        let file = self.nodes[node as usize].file;
        if file == NO_FILE {
            return;
        }
        let next = self.nodes[node as usize].next_name;
        let alone = next == node || next == NONE;
        if !alone {
            let previous = self.ring(node).last().unwrap_or(node);
            self.nodes[previous as usize].next_name = next;
        }
        let hash = file_hash(&self.hasher, file);
        for volume in &mut self.volumes {
            if let Ok(found) = volume.ids.find_entry(hash, |&id| id == node) {
                if alone {
                    found.remove();
                } else {
                    *found.into_mut() = next;
                }
                break;
            }
        }
        let record = &mut self.nodes[node as usize];
        record.file = NO_FILE;
        record.next_name = NONE;
    }

    fn displace(&mut self, node: u32) {
        let file = self.nodes[node as usize].file;
        let volume = (0..self.volumes.len() as u32)
            .map(VolumeId)
            .find(|&volume| {
                self.primary(volume, file)
                    .is_some_and(|first| self.ring(first).any(|other| other == node))
            });
        if let Some(volume) = volume {
            self.displaced.push((volume, file));
        }
        self.forget_file(node);
    }

    fn move_node(
        &mut self,
        node: u32,
        new_parent: u32,
        name: &str,
        unicode: bool,
        volume: VolumeId,
    ) {
        let name = clip(name);
        self.parent_cache = None;
        if new_parent == node || self.is_within(new_parent, node) {
            self.unplace(node);
            return;
        }
        let placed = self.nodes[node as usize].flags & UNPLACED == 0;
        let old_parent = self.nodes[node as usize].parent;
        let own = self.nodes[node as usize].slot;
        let respelled = !fold_eq(self.name_of(node), name);
        let occupant = self
            .find_child(new_parent, name)
            .filter(|&other| other != node);
        if placed {
            self.unkey(node);
            if old_parent != NONE {
                self.nodes[old_parent as usize].children -= 1;
            }
        }
        let name_start = u32::try_from(self.names.len()).expect("Compass index names exceed 4 GiB");
        make_text_room(&mut self.names, name.len());
        self.names.push_str(name);
        let backslash = self.volumes[volume.0 as usize].backslash;
        let record = &mut self.nodes[node as usize];
        self.name_garbage += record.name_len as usize;
        record.parent = new_parent;
        record.name_start = name_start;
        record.name_len = name.len() as u16;
        record.flags &= !(UNPLACED | NON_UNICODE | BACKSLASH);
        if backslash {
            record.flags |= BACKSLASH;
        }
        if !unicode {
            record.flags |= NON_UNICODE;
        }
        if new_parent != NONE {
            self.nodes[new_parent as usize].children += 1;
        }
        if let Some(occupant) = occupant {
            self.absorb(occupant, node);
        }
        self.key(node);
        if placed && old_parent != NONE && old_parent != new_parent {
            self.prune(old_parent);
        }
        if !self.has_path(node) {
            self.remove_under(vec![node]);
        } else if respelled && own != NONE && self.nodes[node as usize].slot == own {
            self.respell(own);
        }
    }

    fn has_path(&self, node: u32) -> bool {
        let mut current = node;
        let mut depth = 0;
        while current != NONE {
            let record = &self.nodes[current as usize];
            if record.flags & (UNPLACED | NON_UNICODE) != 0 || depth > MAX_DEPTH {
                return false;
            }
            depth += 1;
            current = record.parent;
        }
        true
    }

    fn unplace(&mut self, node: u32) {
        if self.nodes[node as usize].flags & UNPLACED != 0
            || self.volumes.iter().any(|volume| volume.root == node)
        {
            return;
        }
        self.remove_under(vec![node]);
        if self.nodes[node as usize].flags & DEAD != 0 {
            return;
        }
        let parent = self.nodes[node as usize].parent;
        self.unkey(node);
        let record = &mut self.nodes[node as usize];
        record.parent = NONE;
        record.name_len = 0;
        record.flags |= UNPLACED;
        if parent != NONE {
            self.nodes[parent as usize].children -= 1;
            self.prune(parent);
        }
        self.parent_cache = None;
    }

    fn absorb(&mut self, from: u32, into: u32) {
        self.parent_cache = None;
        if self.nodes[from as usize].children > 0 {
            let children: Vec<u32> = (0..self.nodes.len() as u32)
                .filter(|&id| {
                    let node = &self.nodes[id as usize];
                    node.parent == from && node.flags & DEAD == 0 && id != into
                })
                .collect();
            for child in children {
                let twin = self
                    .find_child(into, self.name_of(child))
                    .filter(|&twin| twin != child);
                match twin {
                    Some(twin) => self.absorb(child, twin),
                    None => {
                        self.unkey(child);
                        self.nodes[from as usize].children -= 1;
                        self.nodes[child as usize].parent = into;
                        self.nodes[into as usize].children += 1;
                        self.key(child);
                    }
                }
            }
        }
        let slot = self.nodes[from as usize].slot;
        if slot != NONE {
            if self.nodes[into as usize].slot == NONE {
                const OF_THE_RECORD: u16 =
                    DIRECTORY | ODD_NAME | TRAILING_SLASH | TRAILING_BACKSLASH;
                let carried = self.nodes[from as usize].flags & OF_THE_RECORD;
                self.nodes[from as usize].slot = NONE;
                let target = &mut self.nodes[into as usize];
                target.slot = slot;
                target.flags = (target.flags & !OF_THE_RECORD) | carried;
                self.slots[slot as usize].node = into;
            } else {
                self.free_slot(slot);
            }
        }
        if self.nodes[from as usize].file != NO_FILE {
            if self.nodes[into as usize].file == NO_FILE {
                let file = self.nodes[from as usize].file;
                let volume = (0..self.volumes.len() as u32)
                    .map(VolumeId)
                    .find(|&volume| {
                        self.primary(volume, file)
                            .is_some_and(|first| self.ring(first).any(|other| other == from))
                    });
                self.forget_file(from);
                if let Some(volume) = volume {
                    self.attach(into, volume, file);
                }
            } else {
                self.displace(from);
            }
        }
        let parent = self.nodes[from as usize].parent;
        self.unlink(from);
        if parent != NONE && self.nodes[from as usize].flags & UNPLACED == 0 {
            self.nodes[parent as usize].children -= 1;
        }
    }
}

#[cfg(test)]
mod tests;
