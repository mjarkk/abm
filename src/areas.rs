//! The map as meshes, one square at a time, for programs of external users that draw it themselves: a game in a browser loads
//! the squares around the car. Only reads. What stands in one place is cut into the squares; models that are placed more than
//! once come as a list of places, and each of them is fetched once.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use glam::{Affine3A, Vec3};
use serde_json::{Value, json};

use crate::far;
use crate::model::{
    COLLISION_DETAIL, Fnv, Material, Object, Part, Shape, Vertex, World, pack_normal, unpack_normal,
};

/// Metres along the side of a square. Square (0, 0) begins at the origin of the map.
pub const SQUARE: f32 = 128.0;
/// In front of an answer; then the length of the JSON that follows, the vertices, and the indices.
pub const MAGIC: &[u8; 4] = b"ABM1";
/// Longest side of a texture.
const WIDEST: u32 = 1024;
const QUALITY: f32 = 80.0;

struct Placed {
    object: Arc<Object>,
    shape: Arc<Shape>,
}

/// What an answer is made of. Taken while the world is locked; the answer is written after that.
pub struct Request {
    pieces: Vec<Placed>,
    models: Vec<Placed>,
    materials: HashMap<Arc<str>, Arc<Material>>,
    corner: Option<Vec3>,
    detail: i32,
    /// Changes when the answer does.
    pub tag: String,
}

#[derive(Default)]
struct Mesh {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
}

/// The parts drawn when the shape covers `detail` pixels; the simplest ones when it is made to vanish before that.
fn parts(shape: &Shape, detail: i32) -> impl Iterator<Item = &Part> {
    let seen = || {
        let all = shape.parts.iter().map(|p| p.detail);
        all.filter(|d| *d != COLLISION_DETAIL)
    };
    let level = seen().filter(|d| *d <= detail).max().or(seen().min());
    shape.parts.iter().filter(move |p| Some(p.detail) == level)
}

fn request(
    world: &World,
    pieces: Vec<Placed>,
    models: Vec<Placed>,
    corner: Option<Vec3>,
    detail: i32,
) -> Request {
    let mut tag = Fnv::default();
    tag.write(&detail.to_le_bytes());
    let mut materials = HashMap::new();
    for p in pieces.iter().chain(&models) {
        tag.write(&p.object.id.to_le_bytes());
        tag.write(&p.shape.hash.to_le_bytes());
        for v in p.object.transform().to_cols_array() {
            tag.write(&v.to_le_bytes());
        }
    }
    for p in &pieces {
        for part in parts(&p.shape, detail) {
            if let Some((name, m)) = world.materials.get_key_value(part.material.as_str())
                && materials.insert(name.clone(), m.clone()).is_none()
            {
                tag.write(m.json.as_bytes());
            }
        }
    }
    Request {
        pieces,
        models,
        materials,
        corner,
        detail,
        tag: format!("\"{:016x}\"", tag.0),
    }
}

/// Everything in square (x, y).
pub fn square(world: &World, x: i32, y: i32, detail: i32) -> Request {
    let corner = Vec3::new(x as f32, y as f32, 0.0) * SQUARE;
    let middle = corner + Vec3::new(SQUARE, SQUARE, 0.0) / 2.0;
    let mut uses: HashMap<&Arc<str>, u32> = HashMap::new();
    for name in world.objects.values().filter_map(|o| o.shape.as_ref()) {
        *uses.entry(name).or_default() += 1;
    }
    let (mut pieces, mut models) = (vec![], vec![]);
    for o in world.objects.values() {
        let (Some(shape), Some(name)) = (world.shape_of(o), &o.shape) else {
            continue;
        };
        let placed = || Placed {
            object: o.clone(),
            shape: shape.clone(),
        };
        if uses[name] > 1 {
            if square_of(o.position()) == (x, y) {
                models.push(placed());
            }
            continue;
        }
        let (center, radius) = world.sphere(o);
        let away = (center - middle).abs();
        if away.x.max(away.y) <= radius + SQUARE / 2.0 {
            pieces.push(placed());
        }
    }
    request(world, pieces, models, Some(corner), detail)
}

/// One model on its own, where it was made.
pub fn model(world: &World, name: &str, detail: i32) -> Result<Request> {
    let shape = world.shapes.get(name).context("no such model")?;
    let object = Object {
        id: 0,
        class: "TSStatic".into(),
        group: "".into(),
        name: String::new(),
        pos: [0.0; 3],
        rot: None,
        scale: None,
        shape: Some(shape.name.clone()),
        nodes: vec![],
        extra: String::new(),
        rev: 0,
        by: "".into(),
        why: "".into(),
        at: 0,
    };
    let placed = Placed {
        object: Arc::new(object),
        shape: shape.clone(),
    };
    Ok(request(world, vec![placed], vec![], None, detail))
}

fn square_of(p: Vec3) -> (i32, i32) {
    let at = (p / SQUARE).floor();
    (at.x as i32, at.y as i32)
}

fn add(to: &mut Mesh, shape: &Shape, part: &Part, xf: &Affine3A, corner: Option<Vec3>) {
    let (vertices, indices) = (shape.vertices(), shape.indices());
    let indices = &indices[part.first_index as usize..][..part.index_count as usize];
    let own = corner.map(|c| square_of(c + SQUARE / 2.0));
    let from = corner.unwrap_or_default();
    let turn = xf.matrix3.inverse().transpose();
    let mirrored = xf.matrix3.determinant() < 0.0;
    let mut known: HashMap<u32, u32> = HashMap::new();
    for t in indices.chunks_exact(3) {
        let at = [0, 1, 2].map(|k| {
            let v = &vertices[(part.first_vertex + t[k]) as usize];
            xf.transform_point3(Vec3::from(v.pos))
        });
        // A triangle belongs to the square its middle is in, so that each is in exactly one.
        if own.is_some_and(|own| square_of((at[0] + at[1] + at[2]) / 3.0) != own) {
            continue;
        }
        let mut corners = [0, 1, 2].map(|k| {
            *known.entry(t[k]).or_insert_with(|| {
                let v = &vertices[(part.first_vertex + t[k]) as usize];
                let normal = Vec3::from(turn * glam::Vec3A::from(unpack_normal(v.normal)));
                to.vertices.push(Vertex {
                    pos: (at[k] - from).into(),
                    normal: pack_normal(normal.normalize_or(Vec3::Z)),
                    uv: v.uv,
                });
                to.vertices.len() as u32 - 1
            })
        });
        if mirrored {
            corners.swap(1, 2);
        }
        to.indices.extend(corners);
    }
}

impl Request {
    fn material(&self, name: &str) -> Value {
        let Some(m) = self.materials.get(name) else {
            return json!({ "color": [0.5, 0.5, 0.5, 1.0] });
        };
        json!({
            "color": m.color,
            "picture": m.base.is_some(),
            "cut": m.alpha_ref,
            "translucent": m.translucent,
            "two_sided": m.two_sided,
            "roughness": m.roughness,
            "metallic": m.metallic,
            "ground": m.ground,
        })
    }

    /// [`MAGIC`], the length of the JSON, the JSON filled up with spaces to a multiple of 4, vertices, indices. Numbers are
    /// little-endian; a vertex is as [`Vertex`], and its position counts from the corner of the square.
    pub fn answer(&self) -> Vec<u8> {
        let mut meshes: BTreeMap<(&str, bool), Mesh> = BTreeMap::new();
        for p in &self.pieces {
            let (xf, solid) = (p.object.transform(), p.object.collides());
            for part in parts(&p.shape, self.detail) {
                let mesh = meshes.entry((&part.material, solid)).or_default();
                add(mesh, &p.shape, part, &xf, self.corner);
            }
        }
        meshes.retain(|_, m| !m.indices.is_empty());
        let mut places: BTreeMap<&str, Vec<[f32; 12]>> = BTreeMap::new();
        for p in &self.models {
            let mut xf = p.object.transform();
            xf.translation -= glam::Vec3A::from(self.corner.unwrap_or_default());
            let list = places.entry(&p.shape.name).or_default();
            list.push(xf.to_cols_array());
        }
        let (mut first, mut vertices) = (0, 0);
        let mut list = vec![];
        for ((name, solid), m) in &meshes {
            let mut of = self.material(name);
            of["name"] = json!(name);
            of["solid"] = json!(solid);
            of["first_index"] = json!(first);
            of["index_count"] = json!(m.indices.len());
            list.push(of);
            first += m.indices.len();
            vertices += m.vertices.len();
        }
        let models: Vec<Value> = places
            .iter()
            .map(|(name, places)| json!({ "name": name, "places": places }))
            .collect();
        let head = json!({
            "vertices": vertices, "indices": first, "parts": list, "models": models,
        });
        let mut head = head.to_string().into_bytes();
        head.resize(head.len().next_multiple_of(4), b' ');
        let size = 8 + head.len() + vertices * size_of::<Vertex>() + first * 4;
        let mut out = Vec::with_capacity(size);
        out.extend(MAGIC);
        out.extend((head.len() as u32).to_le_bytes());
        out.extend(head);
        for m in meshes.values() {
            out.extend(bytemuck::cast_slice::<_, u8>(&m.vertices));
        }
        let mut before = 0;
        for m in meshes.values() {
            out.extend(m.indices.iter().flat_map(|i| (i + before).to_le_bytes()));
            before += m.vertices.len() as u32;
        }
        out
    }
}

/// The files with the colour and the opacity of a material. `root` is the folder of the level.
pub fn picture_files(world: &World, root: &Path, name: &str) -> Result<[Option<PathBuf>; 2]> {
    let m = world.materials.get(name).context("no such material")?;
    let file = |path: &Option<String>| Some(root.join(world.local_path(path.as_deref()?)?));
    Ok([file(&m.base), file(&m.opacity)])
}

/// The picture of a material as WebP, at most `side` pixels wide and high.
pub fn picture([color, opacity]: &[Option<PathBuf>; 2], side: u32) -> Result<Vec<u8>> {
    let side = side.clamp(1, WIDEST);
    let read = |file: &Option<PathBuf>| far::pixels(file.as_deref()?, side);
    let Some((width, height, mut pixels)) = read(color) else {
        bail!("this material has no picture that can be read");
    };
    if let Some((w, h, opacity)) = read(opacity) {
        for (i, p) in pixels.iter_mut().enumerate() {
            let (x, y) = (i as u32 % width, i as u32 / width);
            p[3] = opacity[(y * h / height * w + x * w / width) as usize][0];
        }
    }
    let made = webp::Encoder::from_rgba(pixels.as_flattened(), width, height).encode(QUALITY);
    Ok(made.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Draft;

    fn number(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    /// The head, the positions and the indices.
    fn read(bytes: &[u8]) -> (Value, Vec<Vec3>, Vec<u32>) {
        assert_eq!(&bytes[..4], MAGIC);
        let body = 8 + number(bytes, 4) as usize;
        let head: Value = serde_json::from_slice(&bytes[8..body]).unwrap();
        let count = |key: &str| head[key].as_u64().unwrap() as usize;
        let after = body + count("vertices") * size_of::<Vertex>();
        assert_eq!(bytes.len(), after + count("indices") * 4);
        let part = |at: usize| f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let vertices = (body..after)
            .step_by(size_of::<Vertex>())
            .map(|at| Vec3::new(part(at), part(at + 4), part(at + 8)));
        let indices = (after..bytes.len()).step_by(4).map(|at| number(bytes, at));
        (head.clone(), vertices.collect(), indices.collect())
    }

    fn world() -> World {
        let shape = |name: &str, script: &str| {
            let none = json!({});
            let made =
                crate::build::run_script(name.into(), script, &none, Vec3::ZERO, None, &|_| true);
            (Arc::from(name), Some(made.unwrap()))
        };
        let object = |id: u64, name: &str, x: f64| {
            let mut o = model(
                &World {
                    shapes: HashMap::from([(name.into(), Arc::new(shape(name, FLOOR).1.unwrap()))]),
                    ..Default::default()
                },
                name,
                1,
            )
            .unwrap()
            .pieces
            .remove(0)
            .object
            .as_ref()
            .clone();
            o.pos[0] = x;
            (id, Some(o))
        };
        let mut world = World::default();
        let draft = Draft {
            shapes: vec![shape("floor", FLOOR), shape("lamp", FLOOR)],
            objects: vec![
                object(1, "floor", 0.0),
                object(2, "lamp", 5.0),
                object(3, "lamp", 300.0),
            ],
            ..Default::default()
        };
        world.commit("a", "", draft);
        world
    }

    /// 200 metres long, so that it reaches into the next square.
    const FLOOR: &str = "mat('m') for i = 0, 19 do \
        quad({i*10,0,0},{i*10+10,0,0},{i*10+10,9,0},{i*10,9,0},{0,0,1,1}) end";

    #[test]
    fn a_piece_is_cut_into_squares_without_loss() {
        let world = world();
        let mut triangles = 0;
        for x in -1..3 {
            let (_, points, indices) = read(&square(&world, x, 0, 1000).answer());
            triangles += indices.len() / 3;
            assert!(indices.iter().all(|i| (*i as usize) < points.len()));
            for t in indices.chunks(3) {
                let middle = t.iter().map(|i| points[*i as usize].x).sum::<f32>() / 3.0;
                assert!((0.0..SQUARE).contains(&middle), "{middle}");
            }
        }
        assert_eq!(triangles, 40);
    }

    #[test]
    fn a_model_placed_twice_comes_as_a_place() {
        let world = world();
        let (head, ..) = read(&square(&world, 2, 0, 1000).answer());
        assert_eq!(head["models"][0]["name"], "lamp");
        assert_eq!(head["models"][0]["places"][0][9], 300.0 - 2.0 * SQUARE);
        assert_eq!(head["indices"], 0);
        let (_, _, indices) = read(&model(&world, "lamp", 1000).unwrap().answer());
        assert_eq!(indices.len(), 120);
        assert!(model(&world, "none", 1).is_err());
    }

    #[test]
    fn the_tag_changes_with_the_square_only() {
        let mut world = world();
        let tags = |w: &World| [0, 1, 2].map(|x| square(w, x, 0, 1000).tag);
        let before = tags(&world);
        let mut lamp = world.objects[&3].as_ref().clone();
        lamp.pos[1] = 4.0;
        let draft = Draft {
            objects: vec![(3, Some(lamp))],
            ..Default::default()
        };
        world.commit("a", "", draft);
        let after = tags(&world);
        assert_eq!(before[..2], after[..2]);
        assert_ne!(before[2], after[2]);
    }

    #[test]
    fn a_picture_takes_its_opacity_from_the_other_file_and_stays_in_the_level() {
        let root = std::env::temp_dir().join(format!("areas-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let color = image::RgbaImage::from_pixel(64, 32, image::Rgba([200, 40, 40, 255]));
        color.save(root.join("a.png")).unwrap();
        let opacity = image::RgbaImage::from_fn(8, 8, |x, _| {
            image::Rgba([if x < 4 { 0 } else { 255 }, 0, 0, 255])
        });
        opacity.save(root.join("o.png")).unwrap();
        let material = |base: &str| {
            let stage = json!({"baseColorMap": base, "opacityMap": "o.png"});
            Material::parse("m", &json!({ "Stages": [stage] })).unwrap()
        };
        let world = |base: &str| World {
            materials: BTreeMap::from([("m".into(), Arc::new(material(base)))]),
            ..Default::default()
        };
        let files = picture_files(&world("a.png"), &root, "m").unwrap();
        let made = picture(&files, 32).unwrap();
        let shown = webp::Decoder::new(&made).decode().unwrap();
        assert_eq!((shown.width(), shown.height()), (32, 16));
        assert_eq!((shown[3], shown[31 * 4 + 3]), (0, 255));
        let out = picture_files(&world("../a.png"), &root, "m").unwrap();
        assert!(out[0].is_none() && picture(&out, 32).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
