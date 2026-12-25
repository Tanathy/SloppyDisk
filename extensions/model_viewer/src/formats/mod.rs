//! Readers: a file's triangles and lines, nothing else (one colour is drawn).

pub mod brep;
mod collada;
mod dxf;
mod fbx;
mod gltf;
mod iges;
mod obj;
mod package;
mod ply;
mod shapes;
mod step;
mod stl;
mod usd;
mod usdc;
mod x3d;
mod xml;

use crate::geo::{Cancelled, Geo, Model, Up};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub const FORMATS: &[&str] = &[
    "stl", "obj", "ply", "off", "gltf", "glb", "fbx", "dae", "3mf", "amf", "usd", "usda", "usdc", "usdz", "wrl", "vrml", "x3d", "x3dv", "step", "stp", "p21", "iges", "igs", "dxf",
];

/// Language keys of what the user is told.
pub const BAD: &str = "model_bad";
pub const EMPTY: &str = "model_empty";
pub const TOO_LARGE: &str = "model_too_large";
/// A real file of the format, in a variant that is not read (compressed, very old, binary).
pub const VARIANT: &str = "model_variant";

/// Which way is up in the file, or a language key.
type Res = Result<Up, &'static str>;

const MAX_FILE: u64 = 2 << 30;

/// None: cancelled meanwhile.
pub fn read(path: &Path, cancel: &AtomicBool) -> Option<Result<Model, &'static str>> {
    // A reader's bug on a crafted file must not take the app down.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load(path, cancel))).map_or_else(|e| (!e.is::<Cancelled>()).then_some(Err(BAD)), Some)
}

fn load(path: &Path, cancel: &AtomicBool) -> Result<Model, &'static str> {
    if std::fs::metadata(path).map_err(|_| BAD)?.len() > MAX_FILE {
        return Err(TOO_LARGE);
    }
    let b = std::fs::read(path).map_err(|_| BAD)?;
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let mut g = Geo::new(cancel);
    let up = match ext.as_str() {
        "stl" => stl::load(&b, &mut g),
        "obj" => obj::load(&b, &mut g),
        "ply" => ply::load(&b, &mut g),
        "off" => ply::off(&b, &mut g),
        "gltf" | "glb" => gltf::load(&b, path.parent().unwrap_or(Path::new("")), &mut g),
        "fbx" => fbx::load(&b, &mut g),
        "dae" => collada::load(&b, &mut g),
        "3mf" => package::load_3mf(&b, &mut g),
        "amf" => package::load_amf(&b, &mut g),
        "usd" | "usda" | "usdc" | "usdz" => usd::load(&b, &mut g),
        "wrl" | "vrml" | "x3d" | "x3dv" => x3d::load(&b, &mut g),
        "step" | "stp" | "p21" => step::load(&b, &mut g),
        "iges" | "igs" => iges::load(&b, &mut g),
        "dxf" => dxf::load(&b, &mut g),
        _ => Err(BAD),
    }?;
    drop(b);
    let skipped = g.skipped;
    Model::new(g, up).ok_or(if skipped > 0 { VARIANT } else { EMPTY })
}

/// Numbers between spaces and commas; what is not a number counts as 0.
fn nums(s: &str) -> impl Iterator<Item = f64> + '_ {
    s.split(|c: char| c.is_ascii_whitespace() || c == ',').filter(|t| !t.is_empty()).map(|t| t.parse().unwrap_or(0.0))
}

/// x, y, z triples of a flat list.
fn triples(v: &[f64]) -> impl Iterator<Item = crate::math::V3> + '_ {
    v.as_chunks::<3>().0.iter().copied()
}

/// Little-endian numbers at any place of a file; None past its end.
fn le<const N: usize>(b: &[u8], at: usize) -> Option<[u8; N]> {
    b.get(at..at.checked_add(N)?)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::*;

    pub fn sample(name: &str) -> Model {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata").join(name);
        read(&p, &AtomicBool::new(false)).unwrap().unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    pub fn from(name: &str, b: &[u8]) -> Result<Model, &'static str> {
        let p = std::env::temp_dir().join(format!("sc_model_{}_{:?}_{name}", std::process::id(), std::thread::current().id()));
        std::fs::write(&p, b).unwrap();
        let r = read(&p, &AtomicBool::new(false)).unwrap();
        let _ = std::fs::remove_file(&p);
        r
    }

    /// The connected bodies of a CAD file as (area, edges without a neighbour), by area; in the file's own units.
    pub fn bodies(name: &str, load: impl Fn(&[u8], &mut Geo) -> Res) -> Vec<(f64, usize)> {
        use std::collections::HashMap;
        let b = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata").join(name)).unwrap();
        let never = AtomicBool::new(false);
        let mut g = Geo::new(&never);
        load(&b, &mut g).unwrap();
        assert_eq!(g.skipped, 0, "{name}");
        let mut ids = HashMap::new();
        let at: Vec<usize> = g.pts.iter().map(|p| { let n = ids.len(); *ids.entry(p.map(|v| (v * 1e3).round() as i64)).or_insert(n) }).collect();
        let mut up: Vec<usize> = (0..ids.len()).collect();
        fn root(up: &mut [usize], mut i: usize) -> usize {
            while up[i] != i {
                up[i] = up[up[i]];
                i = up[i];
            }
            i
        }
        let tris: Vec<[usize; 3]> = g.tris.iter().map(|t| t.map(|i| at[i as usize])).filter(|t| t[0] != t[1] && t[1] != t[2] && t[0] != t[2]).collect();
        let mut edges = HashMap::new();
        for t in &tris {
            for k in 0..3 {
                let (a, b) = (root(&mut up, t[k]), root(&mut up, t[(k + 1) % 3]));
                up[a] = b;
                // Each way once: closed, and wound the same all over.
                let (a, b) = (t[k], t[(k + 1) % 3]);
                *edges.entry((a.min(b), a.max(b))).or_insert(0i32) += if a < b { 1 } else { -1 };
            }
        }
        let mut out: HashMap<usize, (f64, usize)> = HashMap::new();
        for (t, w) in g.tris.iter().map(|t| (t.map(|i| at[i as usize]), t.map(|i| g.pts[i as usize].map(f64::from)))) {
            let c = cross(crate::math::sub(w[1], w[0]), crate::math::sub(w[2], w[0]));
            out.entry(root(&mut up, t[0])).or_default().0 += crate::math::len(c) * 0.5;
        }
        for ((a, _), _) in edges.iter().filter(|e| *e.1 != 0) {
            out.entry(root(&mut up, *a)).or_default().1 += 1;
        }
        let mut v: Vec<_> = out.into_values().filter(|b| b.0 > 1e-6).collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        v
    }

    /// One of the bodies has this area (within 1%), and is closed or not.
    pub fn has(b: &[(f64, usize)], area: f64, closed: bool, what: &str) {
        assert!(b.iter().any(|b| (b.0 / area - 1.0).abs() < 0.01 && (b.1 == 0) == closed), "{what}: no {area} (closed: {closed}) in {b:?}");
    }

    fn size(m: &Model) -> [f32; 3] {
        std::array::from_fn(|k| m.pts.iter().map(|p| p[k]).fold(f32::MIN, f32::max) - m.pts.iter().map(|p| p[k]).fold(f32::MAX, f32::min))
    }

    /// Volume (closed, wound the same way all over) over the cube of the size in x.
    fn volume(m: &Model) -> f64 {
        let p = |i: u32| m.pts[i as usize].map(f64::from);
        let v: f64 = m.tris.iter().map(|t| dot(p(t[0]), cross(p(t[1]), p(t[2]))) / 6.0).sum();
        v.abs() / (size(m)[0] as f64).powi(3)
    }

    fn near(a: f64, b: f64, tol: f64, what: &str) {
        assert!((a - b).abs() <= tol * b.abs().max(1e-9), "{what}: {a}, expected {b}");
    }

    /// The same 2 × 1 × 3 box (z up in the end) in the formats that can be written by hand.
    #[test]
    fn a_box_in_every_text_format() {
        let v: Vec<[i32; 3]> = (0..8).map(|i| [(i & 1) * 2, i >> 1 & 1, (i >> 2) * 3]).collect();
        let f = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        let list = |sep: &str, y_up: bool| v.iter().map(|p| if y_up { format!("{} {} {}", p[0], p[2], -p[1]) } else { format!("{} {} {}", p[0], p[1], p[2]) }).collect::<Vec<_>>().join(sep);
        let faces = |head: &str, add: i32, sep: &str, end: &str| f.iter().map(|q| format!("{head}{} {} {} {}{end}", q[0] + add, q[1] + add, q[2] + add, q[3] + add)).collect::<Vec<_>>().join(sep);
        let tri = |f: &dyn Fn(i32, i32, i32) -> String| f_tris(f);
        let obj = format!("# x\nv {}\ng a\n{}\n", list("\nv ", true), faces("f ", 1, "\n", ""));
        let obj_back = format!("v {}\n{}\n", list("\nv ", true), f.iter().map(|q| format!("f {}/1/1 {}//2 {} \\\n {}", q[0] - 8, q[1] - 8, q[2] - 8, q[3] - 8)).collect::<Vec<_>>().join("\n"));
        let ply = format!("ply\nformat ascii 1.0\ncomment c\nelement vertex 8\nproperty float x\nproperty float y\nproperty float z\nelement face 6\nproperty list uchar int vertex_indices\nend_header\n{}\n{}\n", list("\n", false), faces("4 ", 0, "\n", ""));
        let off = format!("OFF\n# c\n8 6 0\n{}\n{}\n", list("\n", false), faces("4 ", 0, "\n", ""));
        let stl = format!("solid a\n{}endsolid a\n", tri(&|a, b, c| format!("facet normal 0 0 0\nouter loop\nvertex {}\nvertex {}\nvertex {}\nendloop\nendfacet\n", at(&v, a), at(&v, b), at(&v, c))));
        let wrl = format!("#VRML V2.0 utf8\nDEF T Transform {{ translation 5 0 0 children [ Shape {{ geometry IndexedFaceSet {{ coord Coordinate {{ point [ {} ] }} coordIndex [ {} ] }} }} ] }}", list(", ", true), faces("", 0, " ", " -1"));
        let x3d = format!("<X3D><Scene><Transform scale='2 2 2'><Shape><IndexedFaceSet coordIndex='{}'><Coordinate point='{}'/></IndexedFaceSet></Shape></Transform></Scene></X3D>", faces("", 0, " ", " -1"), list(", ", true));
        let usda = format!("#usda 1.0\n(\n upAxis = \"Z\"\n)\ndef Xform \"a\" {{\n def Mesh \"m\" (\n  kind = \"component\"\n ) {{\n  int[] faceVertexCounts = [4,4,4,4,4,4]\n  int[] faceVertexIndices = [{}]\n  point3f[] points = [({})]\n  double3 xformOp:translate = (1, 2, 3)\n  uniform token[] xformOpOrder = [\"xformOp:translate\"]\n }}\n}}\n",
            f.iter().flatten().map(|i| i.to_string()).collect::<Vec<_>>().join(","), list("), (", false).replace(' ', ",").replace("),,(", "),("));
        let dae = format!("<COLLADA><asset><up_axis>Z_UP</up_axis></asset><library_geometries><geometry id='g'><mesh><source id='p'><float_array id='pa' count='24'>{}</float_array><technique_common><accessor source='#pa' count='8' stride='3'/></technique_common></source><vertices id='v'><input semantic='POSITION' source='#p'/></vertices><polylist count='6'><input semantic='VERTEX' source='#v' offset='0'/><vcount>4 4 4 4 4 4</vcount><p>{}</p></polylist></mesh></geometry></library_geometries><library_visual_scenes><visual_scene id='s'><node><rotate>0 0 1 90</rotate><rotate>0 0 1 -90</rotate><instance_geometry url='#g'/></node></visual_scene></library_visual_scenes><scene><instance_visual_scene url='#s'/></scene></COLLADA>", list(" ", false), faces("", 0, " ", ""));
        let amf = format!("<?xml version='1.0'?><amf unit='millimeter'><object id='0'><mesh><vertices>{}</vertices><volume>{}</volume></mesh></object></amf>",
            v.iter().map(|p| format!("<vertex><coordinates><x>{}</x><y>{}</y><z>{}</z></coordinates></vertex>", p[0], p[1], p[2])).collect::<String>(), tri(&|a, b, c| format!("<triangle><v1>{a}</v1><v2>{b}</v2><v3>{c}</v3></triangle>")));
        let dxf = format!("0\nSECTION\n2\nENTITIES\n{}0\nENDSEC\n0\nEOF\n", f.iter().map(|q| format!("0\n3DFACE\n8\n0\n{}", q.iter().enumerate().map(|(k, i)| { let p = v[*i as usize]; format!("1{k}\n{}\n2{k}\n{}\n3{k}\n{}\n", p[0], p[1], p[2]) }).collect::<String>())).collect::<String>());
        let fbx = format!("; FBX 7.4.0 project file\nFBXHeaderExtension:  {{\n FBXVersion: 7400\n}}\nGlobalSettings:  {{\n Properties70:  {{\n  P: \"UpAxis\", \"int\", \"Integer\", \"\",2\n }}\n}}\nObjects:  {{\n Geometry: 10, \"Geometry::\", \"Mesh\" {{\n  Vertices: *24 {{\n   a: {}\n  }}\n  PolygonVertexIndex: *24 {{\n   a: {}\n  }}\n }}\n Model: 20, \"Model::box\", \"Mesh\" {{\n  Properties70:  {{\n   P: \"Lcl Translation\", \"Lcl Translation\", \"\", \"A\",7,0,0\n  }}\n }}\n}}\nConnections:  {{\n C: \"OO\",20,0\n C: \"OO\",10,20\n}}\n",
            list(",", false).replace(' ', ","), f.iter().map(|q| format!("{},{},{},{}", q[0], q[1], q[2], -q[3] - 1)).collect::<Vec<_>>().join(","));
        let old = format!("; FBX 6.1.0 project file\nFBXHeaderExtension:  {{\n FBXVersion: 6100\n}}\nObjects:  {{\n Model: \"Model::box\", \"Mesh\" {{\n  Properties60:  {{\n   Property: \"Lcl Scaling\", \"Lcl Scaling\", \"A+\",2,2,2\n  }}\n  Vertices: {}\n  PolygonVertexIndex: {}\n }}\n GlobalSettings:  {{\n  Properties60:  {{\n   Property: \"UpAxis\", \"int\", \"\",2\n  }}\n }}\n}}\nConnections:  {{\n Connect: \"OO\", \"Model::box\", \"Model::Scene\"\n}}\n",
            list(",", false).replace(' ', ","), f.iter().map(|q| format!("{},{},{},{}", q[0], q[1], q[2], -q[3] - 1)).collect::<Vec<_>>().join(","));
        for (name, text) in [("a.obj", obj), ("b.obj", obj_back), ("a.ply", ply), ("a.off", off), ("a.stl", stl), ("a.wrl", wrl), ("a.x3d", x3d), ("a.usda", usda), ("a.dae", dae), ("a.amf", amf), ("a.dxf", dxf), ("a.fbx", fbx), ("old.fbx", old)] {
            let m = from(name, text.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e}"));
            let s = size(&m);
            assert_eq!((m.pts.len(), m.tris.len(), m.skipped), (8, 12, 0), "{name}");
            near((s[1] / s[0]) as f64, 0.5, 1e-3, name);
            near((s[2] / s[0]) as f64, 1.5, 1e-3, name);
            near(volume(&m), 6.0 / 8.0, 1e-3, name);
        }
    }

    fn at(v: &[[i32; 3]], i: i32) -> String {
        let p = v[i as usize];
        format!("{} {} {}", p[0], p[1], p[2])
    }
    fn f_tris(f: &dyn Fn(i32, i32, i32) -> String) -> String {
        [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]].iter().map(|q| f(q[0], q[1], q[2]) + &f(q[0], q[2], q[3])).collect()
    }

    /// Cut short or full of noise: an answer, not a crash, for every format and every sample.
    #[test]
    fn damaged_files() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata");
        let mut seen = 0;
        for f in std::fs::read_dir(dir).unwrap().flatten() {
            let (name, b) = (f.file_name().into_string().unwrap(), std::fs::read(f.path()).unwrap());
            seen += 1;
            for cut in [0, 1, b.len() / 3, b.len() * 2 / 3, b.len() - 1] {
                let _ = from(&name, &b[..cut]);
            }
            let mut r = 0x2545_f491u32;
            for _ in 0..12 {
                let mut b = b.clone();
                for _ in 0..8 {
                    r ^= r << 13;
                    r ^= r >> 17;
                    r ^= r << 5;
                    let at = r as usize % b.len();
                    b[at] = (r >> 24) as u8;
                }
                let _ = from(&name, &b);
            }
        }
        assert!(seen > 5);
        let deep = "(".repeat(200_000);
        for (name, text) in [("d.step", format!("ISO-10303-21;DATA;#1=CLOSED_SHELL('',{deep}")), ("d.usda", format!("#usda 1.0\ndef Mesh \"a\" {{ int[] a = {deep}")), ("d.wrl", format!("#VRML V2.0 utf8\n{}", "Group { children [ ".repeat(100_000))), ("d.x3d", "<Group>".repeat(100_000)), ("d.fbx", format!("FBXVersion: 7400\n{}", "a: {\n".repeat(100_000)))] {
            assert!(from(name, text.as_bytes()).is_err(), "{name}");
        }
    }

    #[test]
    fn cancelled() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata/brep-shapes.step");
        assert!(read(&p, &AtomicBool::new(true)).is_none());
    }
}
