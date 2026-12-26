// Present one layer's pixels from a shared trace: a full-screen triangle that
// reads the composed display buffer and the first-hit object ids (gbuf.z), keeping
// only `object` (0 keeps everything). Output is premultiplied RGBA, upright.
// Live may trace below the output size, so presentation resamples into it.

// dims: source width, height, object id + 1 (0: all), flags (1: flip y,
// 2: include the void); target_size: output width, height.
struct Present { dims: vec4u, target_size: vec4u }

@group(0) @binding(0) var<uniform> Q: Present;
@group(0) @binding(1) var<storage, read> display: array<vec4f>;
@group(0) @binding(2) var<storage, read> gbuf: array<vec4f>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
  return vec4f(p * 2.0 - 1.0, 0.0, 1.0);
}

fn source_index(x: i32, y: i32) -> u32 {
  let sx = clamp(x, 0, i32(Q.dims.x) - 1);
  let sy = clamp(y, 0, i32(Q.dims.y) - 1);
  return u32(sy) * Q.dims.x + u32(sx);
}

fn source_visible(id: u32) -> bool {
  if (id == 0u && (Q.dims.w & 2u) == 0u) { return false; }
  if (Q.dims.z == 0u) { return true; }
  return id == Q.dims.z || id == 0u;
}

@fragment
fn fs(@builtin(position) frag: vec4f) -> @location(0) vec4f {
  var out_pos = frag.xy;
  if ((Q.dims.w & 1u) != 0u) { out_pos.y = f32(Q.target_size.y) - out_pos.y; }
  let scale = vec2f(f32(Q.dims.x), f32(Q.dims.y)) / vec2f(f32(Q.target_size.x), f32(Q.target_size.y));
  let source_pos = out_pos * scale - vec2f(0.5);
  let base = vec2i(floor(source_pos));
  let fraction = fract(source_pos);
  var color = vec4f(0.0);
  for (var tap = 0u; tap < 4u; tap += 1u) {
    let ox = i32(tap & 1u);
    let oy = i32(tap >> 1u);
    let wx = select(1.0 - fraction.x, fraction.x, ox != 0);
    let wy = select(1.0 - fraction.y, fraction.y, oy != 0);
    let i = source_index(base.x + ox, base.y + oy);
    if (source_visible(u32(gbuf[i].z + 0.5))) {
      color += (wx * wy) * display[i];
    }
  }
  return color;
}
