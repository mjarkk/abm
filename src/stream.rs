//! Loading by distance. BeamNG has 4 GB for the meshes and 8192 material slots, and gives both back when objects are deleted.
//! A map that needs more leaves its models out of the level file: a script of the level creates those near the camera and
//! deletes those far away. The game builds their collision from meshes of its own when the level starts, and those are then
//! deleted too, for it keeps what it built. Beyond what is loaded, simple models of [`crate::far`] stand in.
//!
//! Everything this adds to a level is in [`FOLDER`] and [`GROUP`], and import undoes it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use glam::{Affine3A, Mat3, Vec3};
use rayon::prelude::*;
use serde_json::{Map, Value, json};

use crate::build;
use crate::dae;
use crate::far;
use crate::labels;
use crate::level::{Level, MANIFEST, persistent_id, read_object, write_object};
use crate::model::{
    COLLISION_DETAIL, Material, Object, Part, Shape, Vertex, World, pack_normal, unpack_normal,
};

pub const FOLDER: &str = "art/agentic_stream";
/// What the script of the game reads.
pub const DATA: &str = "art/agentic_stream/stream.json";
/// The objects that left the level file, as they were: for import, the game never reads it.
pub const OBJECTS: &str = "art/agentic_stream/objects.json";
pub const SCRIPT_FILE: &str = "art/agentic_stream/stream.lua";
pub const SCRIPT: &str = include_str!("beamng/stream.lua");
pub const MATERIALS: &str = "art/agentic_stream/main.materials.json";
const PICTURE: &str = "art/agentic_stream/far.color.png";
pub const GROUP: &str = "main/MissionGroup/agentic_stream";
/// The one material that the collision meshes are drawn with: nothing of it is seen.
pub const NO_MATERIAL: &str = "agentic_stream_none";

/// What may be loaded at once. The game has room for about 95 million triangles; cars need some of it too.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    /// A map with no more than this is left whole.
    pub whole: u64,
    /// What a map that is loaded by distance has loaded.
    pub triangles: u64,
    pub slots: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            whole: 80_000_000,
            triangles: 55_000_000,
            slots: 6000,
        }
    }
}

/// Metres of a square that shares one collision mesh. Each takes a material slot, so they are few and large.
const SOLID_CELL: f32 = 512.0;
/// Vertices of one node of a model; the game counts them with 16 bits.
const NODE: usize = 60_000;
/// Objects up to this many metres across are small things, only seen from nearby.
const SMALL_THING: f32 = 8.0;
/// Metres of a square whose small things are loaded together, and what their distance counts as.
const NEAR_UNIT: (f32, f32) = (128.0, 2.0);
/// The same for the rest. Each of these squares has a far view that stands in for it until it is loaded.
const FAR_UNIT: (f32, f32) = (256.0, 0.8);
/// Fields of an object that the game reads only to draw it or to hit it. Anything else may be looked up by a script of
/// the game when the level starts, so such an object stays in the level file.
const PLAIN: [&str; 8] = [
    "__parent",
    "collisionType",
    "decalType",
    "persistentId",
    "useInstanceRenderData",
    "instanceColor",
    "instanceColor1",
    "instanceColor2",
];
const NIGHT: [&str; 2] = ["nightEmissive", "nightEmissiveColor"];

pub struct Plan {
    /// Objects that leave the level file.
    pub streamed: HashSet<u64>,
    /// Path in the level -> content: the data, the script, the materials and so on.
    pub files: Vec<(&'static str, Vec<u8>)>,
    /// Models that this adds, each under its path in the level: the collision of the streamed objects, and the far view.
    pub shapes: Vec<Shape>,
    /// The objects of those, lines of `items.level.json` in [`GROUP`].
    pub lines: String,
}

/// Triangles and material slots: what a shape takes while any copy of it is loaded. The game keeps every level of detail
/// and the collision meshes in the memory of the graphics card.
fn cost(shape: &Shape) -> (u64, u64) {
    let triangles = shape
        .parts
        .iter()
        .map(|p| u64::from(p.index_count / 3))
        .sum();
    let drawn = shape.parts.iter().filter(|p| p.detail != COLLISION_DETAIL);
    let materials: HashSet<&str> = drawn.map(|p| p.material.as_str()).collect();
    (triangles, materials.len() as u64)
}

/// Materials that change with the fields of each copy, such as lamp glass that lights up at night.
fn glowing(world: &World) -> HashSet<&str> {
    let lit = |m: &&Arc<Material>| {
        let json: Value = serde_json::from_str(&m.json).unwrap_or_default();
        json["Stages"].as_array().into_iter().flatten().any(|s| {
            ["instanceEmissive", "instanceDiffuse"]
                .iter()
                .any(|k| s[k] == Value::Bool(true))
        })
    };
    world
        .materials
        .values()
        .filter(lit)
        .map(|m| m.name.as_str())
        .collect()
}

/// Segments of roads that are seen: the game lays them on what is loaded when the level starts.
fn painted_roads(world: &World) -> Vec<(Vec3, Vec3, f32)> {
    let mut out = vec![];
    for o in world.objects.values().filter(|o| &*o.class == "DecalRoad") {
        let material = o.field("material");
        if material
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|m| m.contains("invisible"))
        {
            continue;
        }
        for s in o.nodes.windows(2) {
            let point = |n: [f64; 4]| Vec3::new(n[0] as f32, n[1] as f32, 0.0);
            out.push((point(s[0]), point(s[1]), s[0][3].max(s[1][3]) as f32 / 2.0));
        }
    }
    out
}

/// Box around the placed shape.
fn around(o: &Object, shape: &Shape) -> (Vec3, Vec3) {
    let t = o.transform();
    let (a, b) = (shape.min, shape.max);
    let corners = (0..8).map(|i| {
        let pick = |bit: u32, low: f32, high: f32| if i & bit == 0 { low } else { high };
        t.transform_point3(Vec3::new(
            pick(1, a.x, b.x),
            pick(2, a.y, b.y),
            pick(4, a.z, b.z),
        ))
    });
    crate::model::bounds(corners)
}

fn streams(o: &Object, shape: &Shape, glow: &HashSet<&str>, roads: &[(Vec3, Vec3, f32)]) -> bool {
    if &*o.class != "TSStatic" || !o.name.is_empty() {
        return false;
    }
    let fields = o.fields();
    let lights_up = shape.materials().iter().any(|m| glow.contains(*m));
    let plain = |k: &str| PLAIN.contains(&k) || (!lights_up && NIGHT.contains(&k));
    if !fields.keys().all(|k| plain(k)) {
        return false;
    }
    if fields.get("decalType").and_then(Value::as_str) == Some("None") || roads.is_empty() {
        return true;
    }
    let (min, max) = around(o, shape);
    !roads.iter().any(|(a, b, half)| {
        a.x.min(b.x) - half <= max.x
            && a.x.max(b.x) + half >= min.x
            && a.y.min(b.y) - half <= max.y
            && a.y.max(b.y) + half >= min.y
    })
}

struct Unit<'a> {
    low: [f32; 2],
    high: [f32; 2],
    shapes: Vec<usize>,
    /// Lines of a level file, as the script creates them.
    lines: String,
    objects: Vec<(&'a Object, &'a Shape)>,
}

impl Default for Unit<'_> {
    fn default() -> Self {
        Self {
            low: [f32::MAX; 2],
            high: [f32::MIN; 2],
            shapes: vec![],
            lines: String::new(),
            objects: vec![],
        }
    }
}

/// Triangles in world space less the corner of their square, per material.
#[derive(Default)]
struct Solid(BTreeMap<String, (Vec<Vertex>, Vec<u32>)>);

impl Solid {
    /// What cars hit of one placed shape.
    fn add(&mut self, o: &Object, shape: &Shape, corner: Vec3) {
        let kind = o.field("collisionType");
        let parts: Vec<&Part> = match kind.as_ref().and_then(Value::as_str) {
            Some("None") => return,
            Some("Visible Mesh" | "Visible Mesh Final") => {
                let drawn = |p: &&Part| p.detail != COLLISION_DETAIL;
                let finest = shape.parts.iter().filter(drawn).map(|p| p.detail).max();
                shape
                    .parts
                    .iter()
                    .filter(|p| Some(p.detail) == finest)
                    .collect()
            }
            _ => shape
                .parts
                .iter()
                .filter(|p| p.detail == COLLISION_DETAIL)
                .collect(),
        };
        let t: Affine3A = o.transform();
        // Normals of a stretched shape lean the other way, and a mirrored one is wound the other way.
        let upright = Mat3::from(t.matrix3).inverse().transpose();
        let mirrored = t.matrix3.determinant() < 0.0;
        let (vertices, indices) = (shape.vertices(), shape.indices());
        for p in parts {
            let own =
                &vertices[p.first_vertex as usize..(p.first_vertex + p.vertex_count) as usize];
            let (points, list) = self.0.entry(p.material.clone()).or_default();
            let mut new = vec![u32::MAX; own.len()];
            let from = p.first_index as usize;
            for triangle in indices[from..from + p.index_count as usize].chunks_exact(3) {
                let mut at = [0; 3];
                for (slot, &i) in at.iter_mut().zip(triangle) {
                    let i = i as usize;
                    if new[i] == u32::MAX {
                        new[i] = points.len() as u32;
                        let v = &own[i];
                        let normal = upright * unpack_normal(v.normal);
                        points.push(Vertex {
                            pos: (t.transform_point3(v.pos.into()) - corner).into(),
                            normal: pack_normal(normal.normalize_or(Vec3::Z)),
                            uv: [0.0, 0.0],
                        });
                    }
                    *slot = new[i];
                }
                if mirrored {
                    at.swap(1, 2);
                }
                list.extend(at);
            }
        }
    }

    /// As a model that shows nothing: the collision meshes, and one triangle without size so that it has a level of detail.
    fn shape(self, name: &str) -> Option<Shape> {
        let (mut parts, mut vertices, mut indices) = (vec![], vec![], vec![]);
        let mut add = |node: String, material: &str, detail, own: Vec<Vertex>, list: Vec<u32>| {
            parts.push(Part {
                node,
                detail,
                material: material.to_owned(),
                first_vertex: vertices.len() as u32,
                vertex_count: own.len() as u32,
                first_index: indices.len() as u32,
                index_count: list.len() as u32,
            });
            vertices.extend(own);
            indices.extend(list);
        };
        let mut nodes = 0;
        let mut first = None;
        for (material, (points, list)) in self.0 {
            let (mut own, mut kept): (Vec<Vertex>, Vec<u32>) = (vec![], vec![]);
            let mut new: HashMap<u32, u32> = HashMap::new();
            for triangle in list.chunks_exact(3) {
                if own.len() + 3 > NODE {
                    nodes += 1;
                    add(
                        format!("Colmesh-{nodes}"),
                        &material,
                        COLLISION_DETAIL,
                        std::mem::take(&mut own),
                        std::mem::take(&mut kept),
                    );
                    new.clear();
                }
                for &i in triangle {
                    kept.push(*new.entry(i).or_insert_with(|| {
                        own.push(points[i as usize]);
                        own.len() as u32 - 1
                    }));
                }
            }
            if !kept.is_empty() {
                first = first.or(Some(own[0]));
                nodes += 1;
                add(
                    format!("Colmesh-{nodes}"),
                    &material,
                    COLLISION_DETAIL,
                    own,
                    kept,
                );
            }
        }
        let point = first?;
        add(
            "unseen_a2".into(),
            NO_MATERIAL,
            2,
            vec![point; 3],
            vec![0, 1, 2],
        );
        Some(Shape::new(
            name.into(),
            parts,
            vertices,
            indices,
            true,
            None,
            None,
        ))
    }
}

/// Points on top of the collision meshes, the highest first: the script casts rays at them to know that the meshes are
/// part of the game's collision. Height keeps the ground under the map from answering for them.
fn probes(solids: &[(Shape, Vec3)]) -> Vec<[f32; 3]> {
    let mut found: Vec<Vec3> = solids
        .iter()
        .filter_map(|(shape, corner)| {
            let (vertices, indices) = (shape.vertices(), shape.indices());
            let mut best: Option<Vec3> = None;
            for p in shape.parts.iter().filter(|p| p.detail == COLLISION_DETAIL) {
                let from = p.first_index as usize;
                for triangle in indices[from..from + p.index_count as usize].chunks_exact(3) {
                    let [a, b, c] =
                        std::array::from_fn(|i| &vertices[(p.first_vertex + triangle[i]) as usize]);
                    let up = [a, b, c]
                        .iter()
                        .map(|v| unpack_normal(v.normal))
                        .sum::<Vec3>()
                        .normalize_or_zero()
                        .z;
                    let [a, b, c] = [a, b, c].map(|v| Vec3::from(v.pos));
                    let middle = (a + b + c) / 3.0 + *corner;
                    if up > 0.9
                        && (b - a).cross(c - a).length() > 1.0
                        && best.is_none_or(|best| middle.z > best.z)
                    {
                        best = Some(middle);
                    }
                }
            }
            best
        })
        .collect();
    found.sort_by(|a, b| b.z.total_cmp(&a.z));
    found.iter().take(4).map(|p| p.to_array()).collect()
}

/// How a level is split, or nothing when all of it can be loaded at once. `root` is the folder with its pictures.
pub fn plan(world: &World, level: &str, root: &Path, budget: Budget) -> Option<Plan> {
    let shape_of = |o: &Object| o.shape.as_ref().and_then(|s| world.shapes.get(s));
    let used: BTreeMap<&str, (u64, u64)> = world
        .objects
        .values()
        .filter_map(|o| shape_of(o))
        .map(|s| (&*s.name, cost(s)))
        .collect();
    let (triangles, slots) = used.values().fold((0, 0), |a, c| (a.0 + c.0, a.1 + c.1));
    if triangles <= budget.whole && slots <= budget.slots {
        return None;
    }

    let glow = glowing(world);
    let roads = painted_roads(world);
    let moving: Vec<(&Object, &Arc<Shape>)> = world
        .objects
        .values()
        .filter_map(|o| Some((&**o, shape_of(o)?)))
        .filter(|(o, s)| streams(o, s, &glow, &roads))
        .collect();
    if moving.is_empty() {
        return None;
    }
    let streamed: HashSet<u64> = moving.iter().map(|(o, _)| o.id).collect();
    let staying: HashSet<&str> = world
        .objects
        .values()
        .filter(|o| !streamed.contains(&o.id))
        .filter_map(|o| shape_of(o))
        .map(|s| &*s.name)
        .collect();

    let (mut groups, mut shapes): (Vec<&str>, Vec<(u64, u64)>) = (vec![], vec![]);
    let (mut group_at, mut shape_at) = (HashMap::new(), HashMap::new());
    let mut units: BTreeMap<(i32, i32, bool), Unit> = BTreeMap::new();
    let mut solids: BTreeMap<(i32, i32), Solid> = BTreeMap::new();
    let mut originals = vec![];
    for &(o, shape) in &moving {
        let (min, max) = around(o, shape);
        let middle = (min + max) / 2.0;
        let small = (max.x - min.x).max(max.y - min.y) <= SMALL_THING;
        let square = |edge: f32| {
            (
                (middle.x / edge).floor() as i32,
                (middle.y / edge).floor() as i32,
            )
        };
        let (x, y) = square(if small { NEAR_UNIT.0 } else { FAR_UNIT.0 });
        let unit = units.entry((x, y, small)).or_default();
        for i in 0..2 {
            unit.low[i] = unit.low[i].min(min[i]);
            unit.high[i] = unit.high[i].max(max[i]);
        }
        let shape_index = *shape_at.entry(&*shape.name).or_insert_with(|| {
            // What an object of the level file uses is loaded anyway.
            shapes.push(match staying.contains(&*shape.name) {
                true => (0, 0),
                false => cost(shape),
            });
            shapes.len() - 1
        });
        if !unit.shapes.contains(&shape_index) {
            unit.shapes.push(shape_index);
        }
        unit.objects.push((o, shape));
        let mut line = write_object(world, level, o);
        let group_index = *group_at.entry(&*o.group).or_insert_with(|| {
            groups.push(&o.group);
            groups.len() - 1
        });
        let mut original = line.clone();
        original.insert("_group".into(), group_index.into());
        originals.push(Value::Object(original));
        line.remove("persistentId");
        // The folder that the script makes for them, and no collision: that is loaded already.
        line.insert("__parent".into(), "agentic_stream_loaded".into());
        line.insert("collisionType".into(), "None".into());
        line.insert("decalType".into(), "None".into());
        unit.lines += &format!("{}\n", Value::Object(line));

        let (x, y) = square(SOLID_CELL);
        let corner = Vec3::new(x as f32, y as f32, 0.0) * SOLID_CELL;
        solids.entry((x, y)).or_default().add(o, shape, corner);
    }

    let mut lines = String::new();
    let mut place = |name: String, path: &str, corner: Vec3, collision: &str| {
        let line = json!({
            "class": "TSStatic",
            "name": name,
            "__parent": "agentic_stream",
            "persistentId": persistent_id(path),
            "position": corner.to_array(),
            "shapeName": format!("/levels/{level}/{path}"),
            "collisionType": collision,
            "decalType": "None",
        });
        lines += &format!("{line}\n");
        line
    };
    let mut objects = vec![];
    let solids: Vec<(Shape, Vec3)> = solids
        .into_iter()
        .filter_map(|((x, y), solid)| {
            let path = format!("{FOLDER}/solid_{x}_{y}.dae");
            let shape = solid.shape(&path)?;
            let corner = Vec3::new(x as f32, y as f32, 0.0) * SOLID_CELL;
            let name = format!("agentic_stream_solid_{x}_{y}");
            objects.push(place(name, &path, corner, "Collision Mesh"));
            Some((shape, corner))
        })
        .collect();

    let looks = far::looks(world, root);
    let views: Vec<Option<(Shape, Vec3)>> = units
        .par_iter()
        .map(|(&(x, y, small), unit)| {
            let corner = Vec3::new(x as f32, y as f32, 0.0) * FAR_UNIT.0;
            let path = format!("{FOLDER}/far_{x}_{y}.dae");
            let shape = (!small).then(|| far::view(&path, &unit.objects, &looks, corner))?;
            Some((shape?, corner))
        })
        .collect();

    let mut fixed = staying
        .iter()
        .filter_map(|s| used.get(s))
        .fold((0, 0), |a, c| (a.0 + c.0, a.1 + c.1));
    let mut added = vec![];
    let units: Vec<Value> = units
        .into_iter()
        .zip(views)
        .map(|(((x, y, small), u), view)| {
            let mut unit = json!({
                "box": [u.low[0], u.low[1], u.high[0], u.high[1]],
                "weight": if small { NEAR_UNIT.1 } else { FAR_UNIT.1 },
                "shapes": u.shapes,
                "count": u.objects.len(),
                "lines": u.lines,
            });
            if let Some((shape, corner)) = view {
                let name = format!("agentic_stream_far_{x}_{y}");
                place(name.clone(), &shape.name, corner, "None");
                unit["far"] = name.into();
                fixed = (fixed.0 + cost(&shape).0, fixed.1 + 1);
                added.push(shape);
            }
            unit
        })
        .collect();
    let data = json!({
        "version": 1,
        "level": level,
        "budget": {"triangles": budget.triangles, "slots": budget.slots},
        "fixed": {"triangles": fixed.0, "slots": fixed.1},
        "shapes": shapes,
        "solids": objects,
        "probes": probes(&solids),
        "units": units,
    });
    let originals = json!({"version": 1, "groups": groups, "objects": originals});
    let mut materials = Map::new();
    materials.insert(
        NO_MATERIAL.into(),
        json!({
            "name": NO_MATERIAL,
            "mapTo": NO_MATERIAL,
            "class": "Material",
            "version": 1.5,
            "persistentId": persistent_id(NO_MATERIAL),
            "Stages": [{}, {}, {}, {}],
        }),
    );
    materials.insert(
        far::MATERIAL.into(),
        json!({
            "name": far::MATERIAL,
            "mapTo": far::MATERIAL,
            "class": "Material",
            "version": 1.5,
            "persistentId": persistent_id(far::MATERIAL),
            "translucentBlendOp": "None",
            "Stages": [{
                "baseColorMap": format!("/levels/{level}/{FOLDER}/{}", far::PICTURE),
                "roughnessFactor": 0.85,
                "metallicFactor": 0.0,
            }, {}, {}, {}],
        }),
    );
    let mut picture = Cursor::new(vec![]);
    build::palette()
        .write_to(&mut picture, image::ImageFormat::Png)
        .expect("a picture in memory");
    Some(Plan {
        streamed,
        files: vec![
            (DATA, data.to_string().into()),
            (OBJECTS, originals.to_string().into()),
            (SCRIPT_FILE, SCRIPT.into()),
            (MATERIALS, Value::Object(materials).to_string().into()),
            (PICTURE, picture.into_inner()),
        ],
        shapes: solids
            .into_iter()
            .map(|(shape, _)| shape)
            .chain(added)
            .collect(),
        lines,
    })
}

/// The line of the scene tree for [`GROUP`].
pub fn group_line() -> String {
    let line = json!({"name": "agentic_stream", "class": "SimGroup", "__parent": "MissionGroup", "persistentId": persistent_id(GROUP)});
    format!("{line}\n")
}

/// The objects that left the level file of `level`, each with the folder of the scene tree it was in.
pub(crate) fn read(level: &Path) -> Result<Vec<(String, Map<String, Value>)>> {
    let path = level.join(OBJECTS);
    let text = match fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        other => other.with_context(|| format!("cannot read {}", path.display()))?,
    };
    let mut data: Value = serde_json::from_str(&text).context("objects.json is damaged")?;
    if data["version"] != json!(1) {
        bail!("{} is of a newer version of this program", path.display());
    }
    let groups: Vec<String> = serde_json::from_value(data["groups"].take())?;
    let mut out = vec![];
    for object in data["objects"].as_array_mut().into_iter().flatten() {
        let Value::Object(mut f) = object.take() else {
            bail!("objects.json holds something that is no object");
        };
        let group = f.remove("_group").and_then(|g| g.as_u64());
        let group = group
            .and_then(|g| groups.get(g as usize))
            .context("objects.json names a folder that it does not have")?;
        out.push((group.clone(), f));
    }
    Ok(out)
}

/// Splits a finished level folder in place, for one that was changed after its export. Returns how many objects left the
/// level file; 0 when the whole level can be loaded at once.
pub fn split(folder: &Path, budget: Budget, progress: &(dyn Fn(String) + Sync)) -> Result<usize> {
    if folder.join(DATA).exists() {
        bail!("{} is split already", folder.display());
    }
    let script = folder.join(labels::SCRIPT_FILE);
    match fs::read(&script) {
        Ok(b) if !b.starts_with(labels::SCRIPT_MARK.as_bytes()) => bail!(
            "the level has a script of its own, {}: it cannot be split",
            script.display()
        ),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", script.display())),
    }
    let level = Level::read(folder)?;
    let mut world = World {
        level: level.name.clone(),
        ..Default::default()
    };
    for (name, m) in &level.materials {
        world
            .materials
            .insert(name.as_str().into(), Arc::new(Material::parse(name, m)?));
    }
    let shapes = parking_lot::Mutex::new(HashMap::new());
    level.read_shapes(progress, |s| {
        shapes.lock().insert(s.name.clone(), Arc::new(s));
        Ok(())
    })?;
    world.shapes = shapes.into_inner();

    // Lines that stay are written back as they are.
    let mut scenes: Vec<(String, Vec<(u64, String)>)> = vec![];
    for path in crate::level::files(folder)? {
        if path.file_name().is_none_or(|n| n != "items.level.json") {
            continue;
        }
        let name = level.relative(&path);
        let group: Arc<str> = name.trim_end_matches("/items.level.json").into();
        let mut lines = vec![];
        for line in fs::read_to_string(&path)?.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let mut o = read_object(&world, &group, line)?;
            o.id = world.new_id();
            lines.push((o.id, line.to_owned()));
            world.objects.insert(o.id, Arc::new(o));
        }
        scenes.push((name, lines));
    }
    let Some(plan) = plan(&world, &level.name, folder, budget) else {
        return Ok(0);
    };

    let mut new: Vec<(String, Vec<u8>)> = vec![];
    let top = "main/MissionGroup/items.level.json";
    let mut grouped = false;
    for (name, lines) in scenes {
        let before = lines.len();
        let mut text: String = lines
            .into_iter()
            .filter(|(id, _)| !plan.streamed.contains(id))
            .map(|(_, line)| line + "\n")
            .collect();
        if name == top {
            text += &group_line();
            grouped = true;
        } else if text.lines().count() == before {
            continue;
        }
        new.push((name, text.into_bytes()));
    }
    if !grouped {
        bail!("the level has no {top}");
    }
    new.push((format!("{GROUP}/items.level.json"), plan.lines.into()));
    for shape in &plan.shapes {
        new.push((shape.name.to_string(), dae::write(shape).into()));
    }
    new.extend(
        plan.files
            .into_iter()
            .map(|(path, content)| (path.to_owned(), content)),
    );
    new.push((labels::SCRIPT_FILE.to_owned(), labels::SCRIPT.into()));
    for (name, bytes) in &new {
        let target = folder.join(name);
        fs::create_dir_all(target.parent().unwrap_or(folder))?;
        fs::write(&target, bytes)?;
    }
    // A later export into the folder must write these again, or take them away.
    if let Ok(b) = fs::read(folder.join(MANIFEST)) {
        let mut manifest: Value = serde_json::from_slice(&b)?;
        if let Some(files) = manifest["files"].as_object_mut() {
            for (name, _) in new {
                files.insert(name, "split".into());
            }
        }
        fs::write(folder.join(MANIFEST), serde_json::to_vec(&manifest)?)?;
    }
    Ok(plan.streamed.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level::{export, export_with, import};
    use crate::store::Project;
    use mlua::LuaSerdeExt as _;
    use std::path::PathBuf;

    const ALL: &str = "main/MissionGroup/generated/things";

    /// Two triangles to see and one that only cars hit.
    fn model(name: &str, material: &str) -> Shape {
        let vertex = |x: f32, y: f32, z: f32| Vertex {
            pos: [x, y, z],
            normal: pack_normal(Vec3::Z),
            uv: [0.0, 0.0],
        };
        let part =
            |node: &str, detail, first_vertex, vertex_count, first_index, index_count| Part {
                node: node.into(),
                detail,
                material: material.into(),
                first_vertex,
                vertex_count,
                first_index,
                index_count,
            };
        Shape::new(
            name.into(),
            vec![
                part("seen_a2", 2, 0, 4, 0, 6),
                part("Colmesh-1", COLLISION_DETAIL, 4, 3, 6, 3),
            ],
            vec![
                vertex(0.0, 0.0, 0.0),
                vertex(2.0, 0.0, 0.0),
                vertex(2.0, 2.0, 0.0),
                vertex(0.0, 2.0, 0.0),
                vertex(0.0, 0.0, 1.0),
                vertex(2.0, 0.0, 1.0),
                vertex(0.0, 2.0, 1.0),
            ],
            vec![0, 1, 2, 0, 2, 3, 0, 1, 2],
            true,
            None,
            None,
        )
    }

    /// Forty objects in a row, 200 m apart, each with a model of its own; and some that the game must keep.
    fn row() -> World {
        let mut w = World {
            level: "l".into(),
            ..Default::default()
        };
        w.files.insert(
            "info.json".into(),
            Arc::new(crate::files::LevelFile::new(b"{}")),
        );
        for (name, stage) in [
            ("wall", json!({})),
            ("lamp", json!({"instanceEmissive": true})),
        ] {
            let m = json!({"name": name, "mapTo": name, "class": "Material", "Stages": [stage]});
            w.materials
                .insert(name.into(), Arc::new(Material::parse(name, &m).unwrap()));
        }
        let place = |w: &mut World, name: &str, x: f64, material: &str, fields: Value| {
            let shape = format!("art/x/m{}.dae", w.shapes.len());
            w.shapes
                .insert(shape.as_str().into(), Arc::new(model(&shape, material)));
            let mut extra = json!({"collisionType": "Collision Mesh", "decalType": "None"});
            extra
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            let id = w.new_id();
            let o = Object {
                id,
                class: "TSStatic".into(),
                group: ALL.into(),
                name: name.into(),
                pos: [x, 0.0, 0.0],
                rot: Some([0., 1., 0., -1., 0., 0., 0., 0., 1.]),
                scale: Some([1.0, 1.0, 2.0]),
                shape: Some(shape.as_str().into()),
                nodes: vec![],
                extra: extra.to_string(),
                rev: 0,
                by: "a".into(),
                why: "".into(),
                at: 0,
            };
            w.objects.insert(id, Arc::new(o));
        };
        for i in 0..40 {
            place(&mut w, "", i as f64 * 200.0, "wall", json!({}));
        }
        place(
            &mut w,
            "",
            10.0,
            "wall",
            json!({"collisionType": "Visible Mesh Final"}),
        );
        // Fields that do nothing without a material that glows.
        place(&mut w, "", 20.0, "wall", json!({"nightEmissive": "1"}));
        place(&mut w, "signal", 30.0, "wall", json!({}));
        place(&mut w, "", 40.0, "lamp", json!({"nightEmissive": "1"}));
        place(&mut w, "", 50.0, "wall", json!({"signalInstance": "s"}));
        // Every other one of the row is large enough to be seen from far away.
        for o in w.objects.values_mut() {
            if o.pos[0] % 400.0 == 200.0 {
                Arc::make_mut(o).scale = Some([6.0, 6.0, 2.0]);
            }
        }
        w
    }

    const SMALL: Budget = Budget {
        whole: 30,
        triangles: 30,
        slots: 100,
    };

    fn folders(name: &str) -> (PathBuf, PathBuf) {
        let top =
            std::env::temp_dir().join(format!("agentic-stream-{name}-{}", std::process::id()));
        fs::remove_dir_all(&top).ok();
        let project = top.join("project");
        fs::create_dir_all(project.join("level")).unwrap();
        (top, project)
    }

    /// What must come back of an object, without the names that export made up.
    fn told(w: &World) -> Vec<String> {
        let mut out: Vec<String> = w
            .objects
            .values()
            .filter(|o| &*o.class == "TSStatic")
            .map(|o| {
                let mut fields = o.fields();
                fields.remove("persistentId");
                format!(
                    "{} {} {:?} {:?} {:?} {:?} {}",
                    o.group,
                    o.name,
                    o.pos,
                    o.rot,
                    o.scale,
                    o.shape,
                    Value::Object(fields)
                )
            })
            .collect();
        out.sort();
        out
    }

    fn comes_back(w: &World, level: &Path, to: &Path) {
        import(level, to, &|_| {}).unwrap();
        let (_, back) = Project::open(to).unwrap();
        assert_eq!(told(&back), told(w));
        assert_eq!(back.materials.len(), w.materials.len());
        assert_eq!(back.shapes.len(), w.shapes.len());
        assert!(!to.join("level").join(FOLDER).exists());
    }

    fn lines(level: &Path, group: &str) -> usize {
        fs::read_to_string(level.join(group).join("items.level.json"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    #[test]
    fn a_large_map_is_split_and_comes_back_whole() {
        let (top, project) = folders("export");
        let w = row();
        let out = top.join("out");
        let done = export_with(&w, &project, &out, "l", Some(SMALL)).unwrap();
        // All but the named one, the lamp and the signal.
        assert_eq!(done.streamed, 42);
        assert_eq!(lines(&out, ALL), 3);
        // The collision meshes, and a far view for every other object of the row.
        assert_eq!(lines(&out, GROUP), 37);
        assert!(out.join(PICTURE).is_file());
        assert!(out.join(SCRIPT_FILE).is_file() && out.join(labels::SCRIPT_FILE).is_file());
        // The cars hit the same as before: the first object's mesh, turned a quarter and twice as high.
        let solid = fs::read_to_string(out.join(FOLDER).join("solid_-1_0.dae")).unwrap();
        let solid = dae::read("s", &solid).unwrap();
        assert!(solid.collision_node);
        assert!(
            solid.min.abs_diff_eq(Vec3::new(510.0, 0.0, 2.0), 1e-3),
            "{}",
            solid.min
        );
        comes_back(&w, &out, &top.join("again"));

        // Room for everything again: the level is plain, and what splitting added is gone.
        let done = export(&w, &project, &out, "l").unwrap();
        assert_eq!(done.streamed, 0);
        assert_eq!(lines(&out, ALL), 45);
        assert!(!out.join(DATA).exists() && !out.join(labels::SCRIPT_FILE).exists());
        assert_eq!(lines(&out, GROUP), 0);
        fs::remove_dir_all(top).ok();
    }

    #[test]
    fn a_finished_level_can_be_split_afterwards() {
        let (top, project) = folders("split");
        let w = row();
        let out = top.join("out");
        export_with(&w, &project, &out, "l", None).unwrap();
        assert_eq!(split(&out, SMALL, &|_| {}).unwrap(), 42);
        assert_eq!(lines(&out, ALL), 3);
        assert!(split(&out, SMALL, &|_| {}).is_err(), "twice");
        comes_back(&w, &out, &top.join("again"));
        export_with(&w, &project, &out, "l", None).unwrap();
        assert_eq!(lines(&out, ALL), 45);
        assert!(!out.join(DATA).exists());
        fs::remove_dir_all(top).ok();
    }

    /// The script of the game, with stand-ins for what the game gives it.
    #[test]
    fn the_script_keeps_what_is_near_within_the_budget() {
        let w = row();
        let plan = plan(&w, "l", Path::new("."), SMALL).unwrap();
        let mut data: Value = serde_json::from_slice(&plan.files[0].1).unwrap();
        // The far views take their part of what may be loaded; leave the script room for some objects.
        let room = data["fixed"]["triangles"].as_u64().unwrap() + 21;
        data["budget"]["triangles"] = room.into();
        data["budget"]["slots"] = 1000.into();
        assert_eq!(data["probes"].as_array().unwrap().len(), 4);
        let lua = mlua::Lua::new();
        lua.globals()
            .set("DATA", lua.to_value(&data).unwrap())
            .unwrap();
        lua.load(
            r#"
            loaded, count, camera = {}, 0, {x = 0, y = 0, z = 0}
            solid, built, paused, screen = {}, false, false, 0
            local next_id, texts, read = 0, 0, {}
            local function object(id)
              return {getID = function() return id end, delete = function()
                if loaded[id] then count = count - 1 end
                loaded[id], solid[id] = nil, nil
              end}
            end
            -- the level file has the collision meshes, which the game has built, and the far views
            for i, o in ipairs(DATA.solids) do solid[-i] = o.name end
            built = true
            far, hidden = {}, {}
            for i, u in ipairs(DATA.units) do if u.far then far[u.far] = -1000 - i end end
            function jsonReadFile(path)
              if path == "settings/agentic_stream.json" then return nil end
              assert(path == "levels/l/art/agentic_stream/stream.json", path)
              return DATA
            end
            function jsonEncode(t)
              assert(t.__parent == "agentic_stream_loaded" and t.collisionType == "Collision Mesh")
              return t.name
            end
            Sim = {deserializeObjectFromText = function(text)
              if not text:find("_solid_") then
                assert(text:find('"collisionType":"None"', 1, true) and text:find('"__parent":"agentic_stream_loaded"', 1, true))
                assert(not text:find("\n") and text:sub(-1) == "}", text)
              end
              next_id = next_id + 1
              local id = next_id
              if text:find("_solid_") then
                assert(count == 0, "the collision meshes need the room")
                solid[id] = text
              else
                assert(next(solid) == nil, "streamed beside the collision meshes")
                loaded[id], count = text, count + 1
              end
              return id
            end}
            scenetree = {
              findObjectById = function(id)
                if loaded[id] or solid[id] then return object(id) end
                if id <= -1000 then return {setHidden = function(_, h) hidden[id] = h or nil end} end
              end,
              findObject = function(name)
                if far[name] then return {getID = function() return far[name] end} end
                for id, n in pairs(solid) do if n == name then return object(id) end end
              end,
            }
            be = {reloadCollision = function() built = next(solid) ~= nil end}
            function vec3(x, y, z) return {x = x, y = y, z = z} end
            function castRayStatic() return built and 0.5 or 1 end
            simTimeAuthority = {pause = function(p) paused = p end, getPause = function() return paused end}
            core_gamestate = {
              requestEnterLoadingScreen = function() screen = screen + 1 end,
              requestExitLoadingScreen = function() screen = screen - 1 end,
            }
            function createObject() return {registerObject = function() end, addObject = function() end} end
            function hptimer() return {stop = function() return 0 end} end
            core_camera = {getPosition = function() return camera end}
            function log(level, _, message) assert(level ~= "E" and level ~= "W", message) end
            "#,
        )
        .exec()
        .unwrap();
        let script: mlua::Table = lua.load(SCRIPT).eval().unwrap();
        lua.globals().set("script", script).unwrap();
        lua.load(
            r#"
            local function shape(text) return text:match('"shapeName":"([^"]*)"') end
            local function there(n) for _, s in pairs(loaded) do if shape(s) == "/levels/l/art/x/m" .. n .. ".dae" then return true end end return false end
            -- the far view of every unit is seen unless all of the unit is there
            local function views()
              for i, u in ipairs(DATA.units) do
                if u.far then
                  local complete = u.ids and #u.ids == u.count
                  assert((hidden[-1000 - i] == true) == (complete == true), u.far .. " " .. #u.ids .. "/" .. u.count)
                end
              end
            end
            local function held()
              local triangles, seen = DATA.fixed.triangles, {}
              for _, text in pairs(loaded) do
                local s = shape(text)
                if not seen[s] then seen[s], triangles = true, triangles + 3 end
              end
              return triangles
            end
            local function wait(seconds) for _ = 1, seconds * 10 do script.update(0.1) end end

            script.start("levels/l/")
            assert(screen == 1 and count == 0)
            script.update(100)
            assert(next(solid) == nil, "the collision is built: the meshes go")
            script.update(100)
            assert(count == 0, "streamed before their memory is free")
            wait(6)
            views()
            assert(screen == 0 and there(0) and there(1) and not there(39), "not the near ones at the start")
            local room = DATA.budget.triangles
            assert(held() <= room and held() >= room - 3, held())
            for x = 0, 7800, 130 do
              camera.x = x
              script.update(0.1)
              assert(held() <= DATA.budget.triangles, held())
              views()
            end
            camera.x = 7800
            script.update(0.1)
            assert(there(39) and there(38) and not there(0), "not the near ones at the end")
            camera.x = 0
            script.update(0.1)
            assert(there(0) and there(1) and not there(39), "not loaded a second time")
            camera.x = 7800
            script.update(0.1)

            -- something else rebuilds the collision, without the meshes that are deleted
            be:reloadCollision()
            script.update(0.1)
            assert(paused and count == 0, "everything makes room for the meshes")
            views()
            wait(5.2)
            assert(built and paused)
            wait(6)
            assert(built and not paused and next(solid) == nil and there(39), "not as it was")
            views()
            assert(next(hidden), "no far view was ever hidden")

            script.stop()
            assert(screen == 0)
            "#,
        )
        .exec()
        .unwrap();
        assert!(
            super::plan(&w, "l", Path::new("."), Budget::default()).is_none(),
            "a map that fits is left whole"
        );
    }
}
