//! A project is a folder: `project.json` (settings), `state.bin` (objects, materials, history), `meshes-*.pack`
//! (geometry, laid out as the graphics card wants it, so opening is only a memory map) and `level/` (textures and
//! other files that go into the BeamNG level unchanged; the JSON files directly in it have a history, see `files`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use glam::Vec3;
use memmap2::Mmap;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

use crate::files::{self, LevelFile, LevelFiles};
use crate::model::{
    Change, Draft, Geometry, Material, Object, PackPos, Part, Shape, Vertex, World, now,
};

const FORMAT: u32 = 1;
const MAGIC: &[u8; 16] = b"agentic-pack-01\n";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub format: u32,
    pub name: String,
    pub level: String,
    pub autosave_minutes: u32,
    pub saved_at: u64,
}

pub struct Project {
    pub dir: PathBuf,
    pub settings: Settings,
    pack: u64,
    pack_len: u64,
    pub saved_rev: u64,
    /// The files of `level/` that have a history, as this program last read or wrote them.
    on_disk: LevelFiles,
}

#[derive(Serialize, Deserialize)]
struct ShapeRecord {
    name: Arc<str>,
    parts: Vec<Part>,
    min: [f32; 3],
    max: [f32; 3],
    collision_node: bool,
    billboard: Option<String>,
    script: Option<String>,
    hash: u64,
    at: PackPos,
}

type Pair<K, V> = (K, Option<V>, Option<V>);

#[derive(Serialize, Deserialize)]
struct ChangeRecord {
    rev: u64,
    at: u64,
    by: Arc<str>,
    why: Arc<str>,
    objects: Vec<Pair<u64, Arc<Object>>>,
    /// Numbers of shape records.
    shapes: Vec<Pair<Arc<str>, u32>>,
    materials: Vec<Pair<Arc<str>, String>>,
}

#[derive(Serialize, Deserialize)]
struct State {
    pack: u64,
    pack_len: u64,
    rev: u64,
    next_id: u64,
    objects: Vec<Arc<Object>>,
    /// The first `placed` are the shapes of the world, the rest only live in the history.
    shapes: Vec<ShapeRecord>,
    placed: u32,
    materials: Vec<(Arc<str>, String)>,
    history: Vec<ChangeRecord>,
}

type FileEdits = Vec<Pair<Arc<str>, u32>>;

/// The files in the history. Behind the state in `state.bin`: versions of this program that do not know it read the rest all the same.
#[derive(Serialize, Deserialize)]
struct FileRecords {
    contents: Vec<Arc<LevelFile>>,
    /// Change number, and what it did, as numbers of `contents`.
    changes: Vec<(u64, FileEdits)>,
}

impl FileRecords {
    fn of(history: &[Arc<Change>]) -> Self {
        let mut contents: Vec<Arc<LevelFile>> = vec![];
        let mut number: HashMap<*const LevelFile, u32> = HashMap::new();
        let mut no = |f: &Option<Arc<LevelFile>>| {
            f.as_ref().map(|f| {
                *number.entry(Arc::as_ptr(f)).or_insert_with(|| {
                    contents.push(f.clone());
                    contents.len() as u32 - 1
                })
            })
        };
        let changes = history.iter().filter(|c| !c.files.is_empty()).map(|c| {
            let files = c.files.iter().map(|(k, b, a)| (k.clone(), no(b), no(a)));
            (c.rev, files.collect())
        });
        let changes = changes.collect();
        Self { contents, changes }
    }
}

pub struct PackWriter {
    file: BufWriter<File>,
    pub id: u64,
    pub len: u64,
}

fn pack_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("meshes-{id:x}.pack"))
}

impl PackWriter {
    pub fn create(dir: &Path) -> Result<Self> {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_micros() as u64;
        Self::create_at(&pack_path(dir, id), id)
    }

    fn create_at(path: &Path, id: u64) -> Result<Self> {
        let mut file = BufWriter::with_capacity(1 << 20, File::create_new(path)?);
        file.write_all(MAGIC)?;
        Ok(Self {
            file,
            id,
            len: MAGIC.len() as u64,
        })
    }

    fn append(dir: &Path, id: u64, len: u64) -> Result<Self> {
        let file = OpenOptions::new().append(true).open(pack_path(dir, id))?;
        // Longer than the last saved state says: the rest is from a save that never finished.
        file.set_len(len)?;
        Ok(Self {
            file: BufWriter::with_capacity(1 << 20, file),
            id,
            len,
        })
    }

    pub fn add(&mut self, shape: &Shape) -> Result<()> {
        let (v, i) = (shape.vertices(), shape.indices());
        let at = PackPos {
            vertices: (self.len, v.len() as u32),
            indices: (self.len + size_of_val(v) as u64, i.len() as u32),
        };
        self.file.write_all(bytemuck::cast_slice(v))?;
        self.file.write_all(bytemuck::cast_slice(i))?;
        self.len = at.indices.0 + size_of_val(i) as u64;
        // Mapped slices are read as f32 and u64, which must be aligned.
        let pad = self.len.next_multiple_of(16) - self.len;
        self.file.write_all(&[0; 16][..pad as usize])?;
        self.len += pad;
        *shape.packed.lock() = Some((self.id, at));
        Ok(())
    }

    fn finish(mut self) -> Result<u64> {
        self.file.flush()?;
        self.file.get_ref().sync_data()?;
        Ok(self.len)
    }
}

/// Geometry on disk that belongs to no save yet. The file has no name any more once it is written, so nothing stays
/// behind, also after a crash; the next save copies what is still used into the pack of the project.
pub struct Scratch {
    pack: PackWriter,
    path: PathBuf,
    shapes: Vec<(Shape, PackPos)>,
}

impl Scratch {
    pub fn create(dir: &Path) -> Result<Self> {
        let path = dir.join(format!("scratch-{}.tmp", std::process::id()));
        // Only one merge runs at a time, so this is what a crash left.
        fs::remove_file(&path).ok();
        Ok(Self {
            pack: PackWriter::create_at(&path, 0)?,
            path,
            shapes: vec![],
        })
    }

    pub fn add(&mut self, shape: Shape) -> Result<()> {
        self.pack.add(&shape)?;
        let at = shape.packed.lock().take().context("just packed")?.1;
        let empty = Geometry::Owned {
            vertices: vec![],
            indices: vec![],
        };
        self.shapes.push((shape.moved(empty), at));
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<Shape>> {
        self.pack.file.flush()?;
        // Sound: the file is ours alone and has no name after the next line.
        let map = Arc::new(unsafe { Mmap::map(&File::open(&self.path)?)? });
        fs::remove_file(&self.path)?;
        let there = std::mem::take(&mut self.shapes).into_iter().map(|(s, at)| {
            s.moved(Geometry::Mapped {
                map: map.clone(),
                vertices: at.vertices,
                indices: at.indices,
            })
        });
        Ok(there.collect())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_file(&self.path).ok();
    }
}

/// Files in `level/` that came with a merge. They stay for undo and redo, and are exported only while in use.
const MERGED: &str = "merged-files.json";

pub fn merged_files(dir: &Path) -> Result<BTreeSet<String>> {
    match fs::read(dir.join(MERGED)) {
        Ok(b) => Ok(serde_json::from_slice(&b)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e).context(MERGED),
    }
}

pub fn add_merged_files(dir: &Path, new: impl Iterator<Item = String>) -> Result<()> {
    let mut all = merged_files(dir)?;
    all.extend(new);
    write_atomic(&dir.join(MERGED), &serde_json::to_vec_pretty(&all)?)
}

fn size_in_pack(s: &Shape) -> u64 {
    (size_of_val(s.vertices()) + size_of_val(s.indices())) as u64
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_data()?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// What a save needs; taken under the world's lock, written without it.
pub struct Snapshot {
    objects: Vec<Arc<Object>>,
    shapes: Vec<Arc<Shape>>,
    materials: Vec<Arc<Material>>,
    history: Vec<Arc<Change>>,
    files: LevelFiles,
    level: String,
    rev: u64,
    next_id: u64,
}

impl Snapshot {
    pub fn of(w: &World) -> Self {
        Self {
            objects: w.objects.values().cloned().collect(),
            shapes: w.shapes.values().cloned().collect(),
            materials: w.materials.values().cloned().collect(),
            history: w.history.clone(),
            files: w.files.clone(),
            level: w.level.clone(),
            rev: w.rev,
            next_id: w.next_id,
        }
    }
}

impl Project {
    pub fn is_project(dir: &Path) -> bool {
        dir.join("project.json").is_file()
    }

    pub fn create(
        dir: &Path,
        name: &str,
        level: &str,
        pack: PackWriter,
        world: &World,
    ) -> Result<Self> {
        let settings = Settings {
            format: FORMAT,
            name: name.to_owned(),
            level: level.to_owned(),
            autosave_minutes: 5,
            saved_at: now(),
        };
        let (id, len) = (pack.id, pack.finish()?);
        let mut project = Self {
            dir: dir.to_owned(),
            settings,
            pack: id,
            pack_len: len,
            saved_rev: 0,
            on_disk: world.files.clone(),
        };
        project.save(Snapshot::of(world))?;
        Ok(project)
    }

    pub fn settings_at(dir: &Path) -> Result<Settings> {
        let text = fs::read_to_string(dir.join("project.json"))
            .with_context(|| format!("{} is not a project folder", dir.display()))?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn open(dir: &Path) -> Result<(Self, World)> {
        let settings = Self::settings_at(dir)?;
        if settings.format != FORMAT {
            bail!(
                "this project has format {}, this program reads {FORMAT}",
                settings.format
            );
        }
        let bytes = lz4_flex::decompress_size_prepended(&fs::read(dir.join("state.bin"))?)?;
        let (mut state, rest): (State, _) = postcard::take_from_bytes(&bytes)?;
        let files: Option<FileRecords> = match rest.is_empty() {
            true => None,
            false => Some(postcard::from_bytes(rest)?),
        };
        drop(bytes);
        let mut file_changes = HashMap::new();
        for (rev, list) in files.iter().flat_map(|f| &f.changes) {
            let contents = &files.as_ref().context("just seen")?.contents;
            let content = |i: &Option<u32>| i.and_then(|i| contents.get(i as usize).cloned());
            let list = list
                .iter()
                .map(|(k, b, a)| (k.clone(), content(b), content(a)));
            file_changes.insert(*rev, list.collect::<Vec<_>>());
        }
        let on_disk = files::read(&dir.join("level"))?;
        let file = File::open(pack_path(dir, state.pack))?;
        if file.metadata()?.len() < state.pack_len {
            bail!("the geometry file of this project is incomplete");
        }
        // Sound as long as nobody cuts the file: saves only append, and compacting writes a new file.
        let map = Arc::new(unsafe { Mmap::map(&file)? });

        let mut names: HashSet<Arc<str>> = HashSet::new();
        let mut intern = |s: &mut Arc<str>| match names.get(s) {
            Some(known) => *s = known.clone(),
            None => {
                names.insert(s.clone());
            }
        };
        for o in &mut state.objects {
            let o = Arc::make_mut(o);
            for s in [&mut o.class, &mut o.group, &mut o.by, &mut o.why] {
                intern(s);
            }
            o.shape.as_mut().map(&mut intern);
        }
        let shapes: Vec<Arc<Shape>> = state
            .shapes
            .into_iter()
            .map(|r| {
                Arc::new(Shape {
                    name: r.name,
                    parts: r.parts,
                    min: Vec3::from(r.min),
                    max: Vec3::from(r.max),
                    collision_node: r.collision_node,
                    billboard: r.billboard,
                    script: r.script,
                    hash: r.hash,
                    geometry: Geometry::Mapped {
                        map: map.clone(),
                        vertices: r.at.vertices,
                        indices: r.at.indices,
                    },
                    packed: Mutex::new(Some((state.pack, r.at))),
                    lookup: Default::default(),
                })
            })
            .collect();
        let material = |name: &str, json: &str| -> Result<Arc<Material>> {
            Ok(Arc::new(Material::parse(
                name,
                &serde_json::from_str(json)?,
            )?))
        };
        let mut world = World {
            level: settings.level.clone(),
            rev: state.rev,
            next_id: state.next_id,
            files: on_disk.clone(),
            shapes: shapes[..state.placed as usize]
                .iter()
                .map(|s| (s.name.clone(), s.clone()))
                .collect(),
            ..Default::default()
        };
        world.objects = state.objects.into_iter().map(|o| (o.id, o)).collect();
        for (name, json) in &state.materials {
            world.materials.insert(name.clone(), material(name, json)?);
        }
        for c in state.history {
            let shape = |i: Option<u32>| i.and_then(|i| shapes.get(i as usize).cloned());
            let of_json =
                |name: &str, json: Option<String>| json.map(|j| material(name, &j)).transpose();
            world.history.push(Arc::new(Change {
                rev: c.rev,
                at: c.at,
                by: c.by,
                why: c.why,
                objects: c.objects,
                shapes: c
                    .shapes
                    .into_iter()
                    .map(|(k, b, a)| (k, shape(b), shape(a)))
                    .collect(),
                materials: c
                    .materials
                    .into_iter()
                    .map(|(k, b, a)| Ok((k.clone(), of_json(&k, b)?, of_json(&k, a)?)))
                    .collect::<Result<_>>()?,
                files: file_changes.remove(&c.rev).unwrap_or_default(),
            }));
        }
        let project = Self {
            dir: dir.to_owned(),
            settings,
            pack: state.pack,
            pack_len: state.pack_len,
            saved_rev: state.rev,
            on_disk,
        };
        Ok((project, world))
    }

    /// Takes over files that another program wrote in `level/`, as a change of their own. Gives the names of those that have unsaved
    /// changes here too: these stay, and what the other program wrote is kept beside `level/`.
    pub fn look_outside(&mut self, world: &RwLock<World>) -> Result<Vec<String>> {
        let there = files::read(&self.dir.join("level"))?;
        if there == self.on_disk {
            return Ok(vec![]);
        }
        let (mut draft, mut both) = (Draft::default(), vec![]);
        let mut world = world.write();
        let names: BTreeSet<&Arc<str>> = there.keys().chain(self.on_disk.keys()).collect();
        for name in names {
            let (new, old, ours) = (
                there.get(name),
                self.on_disk.get(name),
                world.files.get(name),
            );
            if new == old || new == ours {
                continue;
            }
            if ours == old {
                draft.files.push((name.clone(), new.map(|f| (**f).clone())));
                continue;
            }
            if let Some(f) = new {
                let aside = self.dir.join(format!("outside-{}-{name}", now()));
                write_atomic(&aside, &f.bytes()?)?;
            }
            both.push(name.to_string());
        }
        if !draft.files.is_empty() {
            world.commit(
                "outside",
                "written in the project folder by another program",
                draft,
            );
        }
        drop(world);
        self.on_disk = there;
        Ok(both)
    }

    fn write_files(&mut self, files: &LevelFiles) -> Result<()> {
        let level = self.dir.join("level");
        for (name, f) in files {
            if self.on_disk.get(name) != Some(f) {
                write_atomic(&level.join(&**name), &f.bytes()?)?;
                self.on_disk.insert(name.clone(), f.clone());
            }
        }
        let gone: Vec<Arc<str>> = self.on_disk.keys().cloned().collect();
        for name in gone.into_iter().filter(|n| !files.contains_key(n)) {
            match fs::remove_file(level.join(&*name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => self.on_disk.remove(&name),
            };
        }
        Ok(())
    }

    /// Gives the shapes that were only in memory, each with its version in the pack: for World::read_from_pack.
    pub fn save(&mut self, snap: Snapshot) -> Result<Vec<(Arc<Shape>, Shape)>> {
        let mut shapes = snap.shapes;
        let placed = shapes.len() as u32;
        let mut number: HashMap<*const Shape, u32> = shapes
            .iter()
            .enumerate()
            .map(|(i, s)| (Arc::as_ptr(s), i as u32))
            .collect();
        for (_, b, a) in snap.history.iter().flat_map(|c| &c.shapes) {
            for s in [b, a].into_iter().flatten() {
                number.entry(Arc::as_ptr(s)).or_insert_with(|| {
                    shapes.push(s.clone());
                    shapes.len() as u32 - 1
                });
            }
        }

        let live: u64 = shapes.iter().map(|s| size_in_pack(s)).sum();
        // Not in any pack yet; the others are read from where they are.
        let mut fresh: HashSet<*const Shape> = HashSet::new();
        let old = self.pack;
        let mut pack = match self.pack_len > live * 2 + (256 << 20) {
            true => PackWriter::create(&self.dir)?,
            false => PackWriter::append(&self.dir, self.pack, self.pack_len)?,
        };
        for s in &shapes {
            let was = *s.packed.lock();
            // A place past the end is from a save that failed.
            let known = was.is_some_and(|(id, at)| {
                let end = at.indices.0 + at.indices.1 as u64 * 4;
                id == pack.id && (id != self.pack || end <= self.pack_len)
            });
            if was.is_none() || matches!(s.geometry, Geometry::Owned { .. }) {
                fresh.insert(Arc::as_ptr(s));
            }
            if !known {
                pack.add(s)?;
            }
        }
        let id = pack.id;
        let len = pack.finish()?;

        let records = shapes.iter().map(|s| ShapeRecord {
            name: s.name.clone(),
            parts: s.parts.clone(),
            min: s.min.into(),
            max: s.max.into(),
            collision_node: s.collision_node,
            billboard: s.billboard.clone(),
            script: s.script.clone(),
            hash: s.hash,
            at: s.packed.lock().expect("just packed").1,
        });
        let shape_no = |s: &Option<Arc<Shape>>| s.as_ref().map(|s| number[&Arc::as_ptr(s)]);
        let json = |m: &Option<Arc<Material>>| m.as_ref().map(|m| m.json.clone());
        let state = State {
            pack: id,
            pack_len: len,
            rev: snap.rev,
            next_id: snap.next_id,
            objects: snap.objects,
            shapes: records.collect(),
            placed,
            materials: snap
                .materials
                .iter()
                .map(|m| (m.name.as_str().into(), m.json.clone()))
                .collect(),
            history: snap
                .history
                .iter()
                .map(|c| ChangeRecord {
                    rev: c.rev,
                    at: c.at,
                    by: c.by.clone(),
                    why: c.why.clone(),
                    objects: c.objects.clone(),
                    shapes: c
                        .shapes
                        .iter()
                        .map(|(k, b, a)| (k.clone(), shape_no(b), shape_no(a)))
                        .collect(),
                    materials: c
                        .materials
                        .iter()
                        .map(|(k, b, a)| (k.clone(), json(b), json(a)))
                        .collect(),
                })
                .collect(),
        };
        let mut bytes = postcard::to_stdvec(&state)?;
        bytes.extend(postcard::to_stdvec(&FileRecords::of(&snap.history))?);
        let bytes = lz4_flex::compress_prepend_size(&bytes);
        self.write_files(&snap.files)?;
        write_atomic(&self.dir.join("state.bin"), &bytes)?;
        self.settings.level = snap.level;
        self.settings.saved_at = now();
        self.write_settings()?;
        (self.pack, self.pack_len, self.saved_rev) = (id, len, snap.rev);
        if old != id {
            fs::remove_file(pack_path(&self.dir, old)).ok();
        }
        shapes.retain(|s| fresh.contains(&Arc::as_ptr(s)));
        if shapes.is_empty() {
            return Ok(vec![]);
        }
        // Sound for the same reason as in open().
        let map = Arc::new(unsafe { Mmap::map(&File::open(pack_path(&self.dir, id))?)? });
        let there = shapes.into_iter().map(|s| {
            let at = s.packed.lock().expect("just packed").1;
            let new = s.moved(Geometry::Mapped {
                map: map.clone(),
                vertices: at.vertices,
                indices: at.indices,
            });
            (s, new)
        });
        Ok(there.collect())
    }

    pub fn write_settings(&self) -> Result<()> {
        write_atomic(
            &self.dir.join("project.json"),
            &serde_json::to_vec_pretty(&self.settings)?,
        )
    }

    /// Continues in a copy; the project it came from stays as it was last saved.
    pub fn save_as(&mut self, dir: &Path, snap: Snapshot) -> Result<Vec<(Arc<Shape>, Shape)>> {
        if dir.exists() && fs::read_dir(dir)?.next().is_some() {
            bail!("{} is not empty", dir.display());
        }
        fs::create_dir_all(dir)?;
        fs::copy(pack_path(&self.dir, self.pack), pack_path(dir, self.pack))?;
        copy_tree(&self.dir.join("level"), &dir.join("level"))?;
        if self.dir.join(MERGED).is_file() {
            fs::copy(self.dir.join(MERGED), dir.join(MERGED))?;
        }
        let mut copy = Self {
            dir: dir.to_owned(),
            settings: self.settings.clone(),
            on_disk: self.on_disk.clone(),
            ..*self
        };
        if let Some(name) = dir.file_name() {
            copy.settings.name = name.to_string_lossy().into_owned();
        }
        let saved = copy.save(snap)?;
        *self = copy;
        Ok(saved)
    }
}

/// On btrfs the copies share their blocks with the originals, so this takes hardly any time or space.
pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    use rayon::prelude::*;
    fs::create_dir_all(to)?;
    let entries = fs::read_dir(from)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.par_iter().try_for_each(|e| {
        let to = to.join(e.file_name());
        match e.file_type()?.is_dir() {
            true => copy_tree(&e.path(), &to),
            false => fs::copy(e.path(), to).map(|_| ()).map_err(Into::into),
        }
    })
}

const _: () = assert!(size_of::<Vertex>() == 24);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Draft;

    fn shape(name: &str, x: f32) -> Shape {
        let vertices = vec![
            Vertex {
                pos: [x, 0., 0.],
                ..Default::default()
            };
            3
        ];
        let part = Part {
            node: "a_a2".into(),
            detail: 2,
            material: "m".into(),
            first_vertex: 0,
            vertex_count: 3,
            first_index: 0,
            index_count: 3,
        };
        Shape::new(
            name.into(),
            vec![part],
            vertices,
            vec![0, 1, 2],
            false,
            None,
            None,
        )
    }

    #[test]
    fn save_open_and_save_as_keep_shapes_history_and_undo() {
        let root = std::env::temp_dir().join(format!("agentic-store-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        fs::create_dir_all(a.join("level")).unwrap();
        let mut w = World {
            level: "l".into(),
            ..Default::default()
        };
        let mut p = Project::create(&a, "a", "l", PackWriter::create(&a).unwrap(), &w).unwrap();
        for x in [1.0, 2.0] {
            let d = Draft {
                shapes: vec![("s".into(), Some(shape("s", x)))],
                ..Default::default()
            };
            w.commit("me", "try", d);
            let tree = w.shapes["s"].lookup.get(&w.shapes["s"]);
            let saved = p.save(Snapshot::of(&w)).unwrap();
            assert_eq!(saved.len(), 1);
            w.read_from_pack(&saved);
            assert_eq!(w.shapes["s"].vertices()[0].pos[0], x);
            let same = w.shapes["s"].lookup.get(&w.shapes["s"]);
            assert!(
                Arc::ptr_eq(&tree, &same),
                "moving the points keeps the lookup"
            );
        }
        let of_history = || {
            w.history
                .iter()
                .flat_map(|c| &c.shapes)
                .flat_map(|(_, b, a)| b.iter().chain(a))
        };
        assert_eq!(of_history().count(), 3);
        assert!(of_history().all(|s| matches!(s.geometry, Geometry::Mapped { .. })));
        let first = w.history[0].shapes[0].2.as_ref().unwrap();
        assert!(Arc::ptr_eq(
            first,
            w.history[1].shapes[0].1.as_ref().unwrap()
        ));
        assert_eq!(first.vertices()[0].pos[0], 1.0);
        assert!(p.save(Snapshot::of(&w)).unwrap().is_empty());
        w.commit(
            "me",
            "third",
            Draft {
                shapes: vec![("s".into(), Some(shape("s", 3.0)))],
                ..Default::default()
            },
        );
        p.save_as(&b, Snapshot::of(&w)).unwrap();

        let (_, old) = Project::open(&a).unwrap();
        assert_eq!(old.shapes["s"].vertices()[0].pos[0], 2.0);
        let (_, mut new) = Project::open(&b).unwrap();
        assert_eq!(new.shapes["s"].vertices()[0].pos[0], 3.0);
        let last = new.rev;
        new.undo(last, "me").unwrap();
        assert_eq!(new.shapes["s"].vertices()[0].pos[0], 2.0);
        fs::remove_dir_all(root).unwrap();
    }
}
