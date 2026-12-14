//! A GLB writer (glTF 2.0 binary container): one BIN buffer, buffer views
//! aligned to 4 bytes, accessors with min and max where glTF requires them.

use serde_json::{Map, Value, json};

/// Builds the JSON and BIN chunks of a GLB.
#[derive(Default)]
pub struct GlbWriter {
    bin: Vec<u8>,
    pub views: Vec<Value>,
    pub accessors: Vec<Value>,
}

/// glTF component types.
pub const FLOAT: u32 = 5126;
pub const UNSIGNED_SHORT: u32 = 5123;
pub const UNSIGNED_INT: u32 = 5125;
/// Buffer view targets.
pub const ARRAY_BUFFER: u32 = 34962;
pub const ELEMENT_ARRAY_BUFFER: u32 = 34963;

impl GlbWriter {
    /// A buffer view over `bytes`, 4-byte aligned.
    pub fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        let index = self.begin_view(bytes.len(), target);
        self.bin.extend_from_slice(bytes);
        index
    }

    fn begin_view(&mut self, size: usize, target: Option<u32>) -> usize {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
        let mut v = Map::new();
        v.insert("buffer".into(), json!(0));
        v.insert("byteOffset".into(), json!(self.bin.len()));
        v.insert("byteLength".into(), json!(size));
        if let Some(t) = target {
            v.insert("target".into(), json!(t));
        }
        self.bin.reserve(size);
        self.views.push(Value::Object(v));
        self.views.len() - 1
    }

    /// A float accessor of `N`-component items (with min and max when asked).
    pub fn floats<const N: usize>(&mut self, items: &[[f32; N]], bounds: bool) -> usize {
        let view = self.begin_view(std::mem::size_of_val(items), Some(ARRAY_BUFFER));
        for item in items.as_flattened() {
            self.bin.extend_from_slice(&item.to_le_bytes());
        }
        let kind = match N {
            1 => "SCALAR",
            2 => "VEC2",
            3 => "VEC3",
            4 => "VEC4",
            16 => "MAT4",
            _ => panic!("no glTF type has {N} components"),
        };
        let mut a = Map::new();
        a.insert("bufferView".into(), json!(view));
        a.insert("componentType".into(), json!(FLOAT));
        a.insert("count".into(), json!(items.len()));
        a.insert("type".into(), json!(kind));
        if bounds && !items.is_empty() {
            let mut min = [f32::INFINITY; N];
            let mut max = [f32::NEG_INFINITY; N];
            for item in items {
                for i in 0..N {
                    min[i] = min[i].min(item[i]);
                    max[i] = max[i].max(item[i]);
                }
            }
            a.insert("min".into(), json!(min.as_slice()));
            a.insert("max".into(), json!(max.as_slice()));
        }
        self.accessors.push(Value::Object(a));
        self.accessors.len() - 1
    }

    /// An index accessor (u16 when every index fits, else u32).
    pub fn indices(&mut self, indices: &[u32]) -> usize {
        let wide = indices.iter().any(|&i| i >= 65535);
        self.indices_as(indices, wide)
    }

    /// An index accessor of a chosen width (a range of a larger index keeps
    /// the whole index's type, as three.js exports group ranges).
    pub fn indices_as(&mut self, indices: &[u32], wide: bool) -> usize {
        self.index_data(indices.iter().copied(), wide)
    }

    pub(crate) fn index_data(
        &mut self,
        indices: impl ExactSizeIterator<Item = u32>,
        wide: bool,
    ) -> usize {
        let count = indices.len();
        let view = self.begin_view(count * if wide { 4 } else { 2 }, Some(ELEMENT_ARRAY_BUFFER));
        if wide {
            for i in indices {
                self.bin.extend_from_slice(&i.to_le_bytes());
            }
        } else {
            for i in indices {
                self.bin.extend_from_slice(&(i as u16).to_le_bytes());
            }
        }
        self.accessors.push(json!({
            "bufferView": view,
            "componentType": if wide { UNSIGNED_INT } else { UNSIGNED_SHORT },
            "count": count,
            "type": "SCALAR",
        }));
        self.accessors.len() - 1
    }

    /// The GLB file for `document` (its `buffers`, `bufferViews`, and
    /// `accessors` are set here).
    pub fn finish(mut self, mut document: Map<String, Value>) -> Vec<u8> {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
        if !self.bin.is_empty() {
            document.insert("buffers".into(), json!([{ "byteLength": self.bin.len() }]));
            document.insert("bufferViews".into(), Value::Array(self.views));
        }
        if !self.accessors.is_empty() {
            document.insert("accessors".into(), Value::Array(self.accessors));
        }
        // Reserve the file and JSON headers. Fill in their lengths after
        // serializing, so a large scene never needs a second JSON buffer.
        let mut out = vec![0; 20];
        serde_json::to_writer(&mut out, &document).expect("JSON");
        while !out.len().is_multiple_of(4) {
            out.push(b' ');
        }
        let json_length = out.len() - 20;
        if !self.bin.is_empty() {
            out.reserve(8 + self.bin.len());
            out.extend_from_slice(&(self.bin.len() as u32).to_le_bytes());
            out.extend_from_slice(b"BIN\0");
            out.extend_from_slice(&self.bin);
        }
        let total = out.len() as u32;
        out[0..4].copy_from_slice(b"glTF");
        out[4..8].copy_from_slice(&2u32.to_le_bytes());
        out[8..12].copy_from_slice(&total.to_le_bytes());
        out[12..16].copy_from_slice(&(json_length as u32).to_le_bytes());
        out[16..20].copy_from_slice(b"JSON");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_glb_the_loader_reads() {
        let mut w = GlbWriter::default();
        let pos = w.floats(
            &[[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            true,
        );
        let idx = w.indices(&[0, 1, 2]);
        let mut doc = Map::new();
        doc.insert("asset".into(), json!({ "version": "2.0" }));
        doc.insert(
            "meshes".into(),
            json!([{ "primitives": [{ "attributes": { "POSITION": pos }, "indices": idx }] }]),
        );
        doc.insert("nodes".into(), json!([{ "mesh": 0 }]));
        doc.insert("scenes".into(), json!([{ "nodes": [0] }]));
        let glb = w.finish(doc);
        assert_eq!(glb.len() % 4, 0);
        let (model, _, facts) = crate::model_import::import(&glb).unwrap();
        assert_eq!(
            model.meshes[0].primitives[0].indices.as_deref(),
            Some(&[0, 1, 2][..])
        );
        assert_eq!((facts.vertices, facts.triangles), (3, 1));
    }
}
