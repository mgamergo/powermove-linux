@group(1) @binding(0) var tlas: acceleration_structure;

fn intersect_from(ro: vec3f, rd: vec3f, minimum: f32, tmax: f32, any: bool) -> Hit {
  var h = Hit(tmax, -1, vec2f(0.0), 0u);
  if (arrayLength(&pos) < 3u || P.opts.z == 0u) { return h; }
  var rq: ray_query;
  var flags = RAY_FLAG_FORCE_OPAQUE;
  if (any) { flags |= RAY_FLAG_TERMINATE_ON_FIRST_HIT; }
  rayQueryInitialize(&rq, tlas, RayDesc(flags, 0xffu, minimum, tmax, ro, rd));
  rayQueryProceed(&rq);
  let x = rayQueryGetCommittedIntersection(&rq);
  if (x.kind != RAY_QUERY_INTERSECTION_TRIANGLE) { return h; }
  return Hit(x.t, i32(x.primitive_index + x.instance_custom_data), x.barycentrics, x.instance_index);
}
