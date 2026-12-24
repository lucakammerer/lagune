use std::collections::{BTreeMap, BTreeSet, VecDeque};

use engine::{FileId, Kind, Op, Tree};
use oorandom::Rand64;

use crate::{Plan, disk::Disk, server};
use server::Server;

/// A device that runs the engine: it scans the disk and sends what the engine plans.
pub struct Device {
    plan: Plan,
    synced: Tree,
    /// The disk at the last scan. The user may have changed it since.
    local: Tree,
    /// What is left of the plan from `synced` to `local`.
    ops: VecDeque<Op>,
    ids: BTreeMap<u64, FileId>,
}

impl Device {
    pub fn new(plan: Plan) -> Self {
        Self {
            plan,
            synced: Tree::default(),
            local: Tree::default(),
            ops: VecDeque::new(),
            ids: BTreeMap::new(),
        }
    }

    pub fn scan(&mut self, disk: &Disk, rng: &mut Rand64) -> Result<(), String> {
        self.local = Tree::default();
        self.ops.clear();
        let mut folders = BTreeMap::from([("", FileId::ROOT)]);
        for (path, entry) in disk.iter() {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let id = *self.ids.entry(entry.inode).or_insert_with(|| {
                FileId(u128::from(rng.rand_u64()) << 64 | u128::from(rng.rand_u64()))
            });
            folders.insert(path, id);
            let create = Op::Create {
                id,
                parent: folders[parent],
                name: name.into(),
                kind: match &entry.bytes {
                    Some(bytes) => Kind::File(server::hash(bytes)),
                    None => Kind::Folder,
                },
            };
            self.local
                .apply(&create)
                .map_err(|error| format!("engine refused {path:?} from the disk: {error:?}"))?;
        }
        Ok(())
    }

    /// Sends the next operation. False if there is none. Bytes that the server accepted go to
    /// `kept`, because from then on it must never lose them.
    pub fn sync_one(
        &mut self,
        disk: &Disk,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        rng: &mut Rand64,
    ) -> Result<bool, String> {
        if self.ops.is_empty() {
            self.ops = (self.plan)(&self.synced, &self.local).into();
        }
        let Some(op) = self.ops.pop_front() else {
            return Ok(false);
        };
        let bytes = match (&op, server::content(&op)) {
            (Op::Create { id, .. } | Op::Edit { id, .. }, Some(content)) => {
                let bytes = disk.read(&crate::path(&self.local, *id));
                if bytes.map(server::hash) != Some(content) {
                    // Changed, moved or gone since the scan.
                    self.scan(disk, rng)?;
                    return Ok(true);
                }
                bytes
            }
            _ => None,
        };
        if let Op::Delete { id } = op
            && let Some(node) = self.local.get(id)
        {
            return Err(format!("{op:?}, but the user still has {:?}", node.name));
        }
        server.apply(&op, bytes)?;
        kept.extend(bytes.map(<[u8]>::to_vec));
        self.synced
            .apply(&op)
            .map_err(|error| format!("engine refused {op:?}: {error:?}"))?;
        Ok(true)
    }
}
