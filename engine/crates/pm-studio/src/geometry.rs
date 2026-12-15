//! One BLAS per prototype and one TLAS over all placements. The portable and
//! hardware paths read the same transforms and triangle offsets.
use crate::{
    bvh,
    gpu::{RtGeometry, RtPlacement},
    math::{Vec3, v3},
    scatter::Instance,
    scene::{Prepared, Scene},
};
use glam::{Mat4, Vec3 as G};
#[derive(Clone, Debug)]
pub struct Instancing {
    pub geometries: Vec<RtGeometry>,
    pub placements: Vec<RtPlacement>,
    pub top_nodes: usize,
}
pub fn matrix(i: &Instance) -> Mat4 {
    let m = i.matrix();
    Mat4::from_cols_array(&[
        m[0], m[4], m[8], 0., m[1], m[5], m[9], 0., m[2], m[6], m[10], 0., m[3], m[7], m[11], 1.,
    ])
}
pub fn transformed_bounds(bounds: (Vec3, Vec3), m: Mat4) -> (Vec3, Vec3) {
    let (a, b) = bounds;
    (0..8)
        .map(|i| {
            let p = m.transform_point3(G::new(
                if i & 1 == 0 { a.x } else { b.x },
                if i & 2 == 0 { a.y } else { b.y },
                if i & 4 == 0 { a.z } else { b.z },
            ));
            v3(p.x, p.y, p.z)
        })
        .fold(
            (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |(a, b), p| (a.min(p), b.max(p)),
        )
}
impl Scene {
    /// Resolve terrain meshes and scatter once, before keeping a resident scene.
    /// Explicit instances replace the implicit identity placement of each object.
    pub fn expanded(&self) -> Result<Self, String> {
        self.validate()?;
        let mut s = self.clone();
        let mut displaced_triangles = 0usize;
        for d in &self.displacements {
            let mesh = s
                .objects
                .get_mut(d.object)
                .ok_or("displacement source out of range")?;
            d.validate(self.objects.len(), &mesh.mesh)?;
            displaced_triangles += mesh.mesh.indices.len() * 4usize.pow(d.subdivision);
            if displaced_triangles > 2_000_000 {
                return Err("scene displacement exceeds two million triangles".into());
            }
            mesh.mesh = d.apply(&mesh.mesh);
        }
        s.displacements.clear();
        for t in &self.terrains {
            t.validate(self.materials.len())?;
        }
        for scatter in &self.scatters {
            scatter.validate(self)?;
        }
        s.terrains = self
            .terrains
            .iter()
            .map(|t| t.baked(t.resolution_for_camera(&self.camera)))
            .collect();
        if !self.terrains.is_empty() || !self.scatters.is_empty() {
            if s.instances.is_empty() {
                s.instances = (0..s.objects.len())
                    .map(|object| Instance {
                        object,
                        ..Default::default()
                    })
                    .collect();
            }
            for scatter in &self.scatters {
                let generated = scatter.generate(&s);
                if s.instances.len() + generated.len() > 1_000_000 {
                    return Err("scene exceeds one million instances".into());
                }
                s.instances.extend(generated);
            }
            let mut layers = s
                .layers
                .clone()
                .unwrap_or_else(|| (0..s.objects.len() as u32).collect());
            layers.resize(s.objects.len(), 0);
            for terrain in s.terrains.clone() {
                let meshes = if terrain.blend > 0. || terrain.natural {
                    let mesh = terrain.blended_mesh(&s.materials);
                    let material = s.materials.len();
                    s.materials.push(crate::scene::Material {
                        base: Vec3::splat(1.),
                        procedural: 1,
                        roughness: 0.88,
                        ..s.materials[terrain.material]
                    });
                    vec![(material, mesh)]
                } else {
                    terrain.meshes()
                };
                for (material, mesh) in meshes {
                    let object = s.objects.len();
                    s.objects.push(crate::scene::Object { mesh, material });
                    layers.push(object as u32);
                    s.instances.push(Instance {
                        object,
                        ..Default::default()
                    });
                }
            }
            s.layers = Some(layers);
            s.terrains.clear();
            s.scatters.clear();
        }
        if s.instances.len() > 1_000_000 {
            return Err("scene exceeds one million instances".into());
        }
        for i in &s.instances {
            i.validate(s.objects.len())?;
        }
        s.validate()?;
        Ok(s)
    }
}
// The three loops below transpose a 4×4 matrix into rows of three: each
// index reads the same column of every row, which an iterator over one row
// would not express.
#[allow(clippy::needless_range_loop)]
pub fn prepare(s: &Scene) -> Prepared {
    let transforms: Vec<_> = s.instances.iter().map(matrix).collect();
    let local_bounds: Vec<_> = s.objects.iter().map(|o| o.mesh.bounds()).collect();
    let boxes = s.instances.iter().zip(&transforms).map(|(i, m)| {
        let (a, b) = transformed_bounds(local_bounds[i.object], *m);
        [a, b, a]
    });
    let (top, order) = bvh::build_iter(boxes);
    let mut out = s.prepare_buffers();
    out.nodes = bvh::widen(&top);
    let top_nodes = out.nodes.len();
    let mut roots = Vec::with_capacity(s.objects.len());
    let mut geometries = Vec::with_capacity(s.objects.len());
    for index in 0..s.objects.len() {
        let first_vertex = out.positions.len() as u32;
        roots.push(out.nodes.len() as u32);
        s.append_blas(&mut out, index..index + 1);
        geometries.push(RtGeometry {
            first_vertex,
            vertex_count: out.positions.len() as u32 - first_vertex,
        });
    }
    let mut placements = Vec::with_capacity(order.len());
    for i in order.into_iter().map(|i| i as usize) {
        let inst = &s.instances[i];
        let m = transforms[i];
        let inv = m.inverse();
        let normal = inv.transpose().to_cols_array_2d();
        let iv = inv.to_cols_array_2d();
        let mw = m.to_cols_array_2d();
        for r in 0..3 {
            out.sdata.push([iv[0][r], iv[1][r], iv[2][r], iv[3][r]]);
        }
        for r in 0..3 {
            out.sdata.push([
                normal[0][r],
                normal[1][r],
                normal[2][r],
                match r {
                    0 => roots[inst.object] as f32,
                    1 => inst.layer.map_or(0., |l| ((l + 1) * 2) as f32),
                    _ => 0.,
                },
            ]);
        }
        for r in 0..3 {
            out.sdata.push([mw[0][r], mw[1][r], mw[2][r], 0.]);
        }
        placements.push(RtPlacement {
            geometry: inst.object,
            triangle_offset: geometries[inst.object].first_vertex / 3,
            transform: std::array::from_fn(|i| mw[i % 4][i / 4]),
        });
    }
    out.sdata.extend(s.world.pack(&out.lights));
    out.instancing = Some(Instancing {
        geometries,
        placements,
        top_nodes,
    });
    out
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prototypes_keep_their_layers_and_per_face_materials() {
        let mut s = crate::scene::preset("hero", "blue", 0.).unwrap();
        s.objects.truncate(2);
        s.layers = Some(vec![73]);
        s.objects[0].material = 0;
        s.objects[1].material = 2;
        let mesh = &mut s.objects[0].mesh;
        mesh.colors = vec![v3(1., 0., 0.); mesh.positions.len()];
        mesh.triangle_materials = vec![1; mesh.indices.len()];
        let split = mesh.indices.len();
        s.instances = vec![
            Instance::default(),
            Instance {
                object: 1,
                ..Default::default()
            },
        ];
        let p = s.prepare();
        assert!(p.tris[..split].iter().all(|t| t.uv2m[2..] == [1., 73.]));
        assert!(p.tris[split..].iter().all(|t| t.uv2m[2..] == [2., 1.]));
        assert_eq!(p.materials[0].policy[1], 23.);
        assert_eq!(p.materials[1].policy[1], 23.);
        assert_eq!(p.materials[2].policy[1], 7.);
    }

    #[test]
    fn hundred_thousand_instances_keep_one_mesh() {
        let mut s = crate::scene::preset("hero", "blue", 0.).unwrap();
        s.objects.truncate(1);
        s.instances = (0..100000)
            .map(|i| Instance {
                position: v3((i % 400) as f32 * 200., 0., (i / 400) as f32 * 200.),
                ..Default::default()
            })
            .collect();
        let p = s.prepare();
        let meta = p.instancing.as_ref().unwrap();
        assert_eq!(meta.geometries.len(), 1);
        assert_eq!(meta.placements.len(), 100000);
        assert_eq!(p.tris.len(), s.objects[0].mesh.indices.len());
        assert!(p.sdata.len() < 1_000_100);
        assert!(p.nodes.len() < 110000);
        assert!(meta.placements.iter().all(|i| i.geometry == 0));
    }
}
