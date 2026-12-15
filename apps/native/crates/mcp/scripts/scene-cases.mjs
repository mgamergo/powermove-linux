// Exercise the pinned renderer against a synthetic host, without opening the app.
import fs from 'node:fs';
import { evaluate } from './oracle.mjs';
import { z, zodVersion } from './fixture-deps.mjs';

export function writeCases(file, source, fixtures) {
  const evidence = `${source}; zod ${zodVersion}; synthetic static 3D layers; no live app or native output`;
  fs.writeFileSync(new URL('../fixtures/' + file, import.meta.url), JSON.stringify({ evidence, fixtures }, null, 2) + '\n');
}

function canonical(value) {
  if (Array.isArray(value)) return value.map(canonical);
  if (!value || typeof value !== 'object') return value;
  return Object.fromEntries(Object.keys(value).sort().map(key => [key, canonical(value[key])]));
}

export function sceneCases(read) {
  const base = 'apps/desktop/src/renderer/src/';
  const legacy = base + 'legacy/';
  const schema = evaluate(read(base + 'core/scene3d/schema.ts'), [
    'parseScene', 'validateSceneChannel', 'sceneProperties', 'objectSchema', 'lightSchema', 'cameraSchema', 'environmentSchema',
  ], { z, layer3DProperties: (...args) => layers.layer3DProperties(...args) });
  const layers = evaluate(read(base + 'core/scene3d/layers.ts'), [
    'layer3DRole', 'layer3DProperties', 'compositionScene', 'initializeLayer3D',
  ], schema);
  const project = {
    id: 'synthetic-scene', name: 'Synthetic scene', w: 640, h: 360, fps: 30, dur: 12, revision: 0, layers: [],
    assets: {
      model: { id: 'model', name: 'Synthetic model', kind: 'model', format: 'glb' },
      image: { id: 'image', name: 'Synthetic texture', kind: 'image' },
    },
  };
  let serial = 0;
  const PM = {
    proj: project, time: 0, sel: { layers: [], keys: [], chan: null }, CH: {},
    uid: prefix => `${prefix}_synthetic_${serial++}`, evP: (_layer, property) => property.v,
    active: layer => layer.on !== false, layerDefinition: () => null,
  };
  const model = read(legacy + 'core/model.ts');
  const space = read(legacy + 'core/space-3d.ts');
  const { CHANNELS_3D } = evaluate(space.match(/export const CHANNELS_3D = .*;/)[0], ['CHANNELS_3D']);
  const factory = model.slice(model.indexOf('const P ='), model.indexOf('/* ── project factory'));
  evaluate('const uid=PM.uid;\n' + factory, [], { PM, CHANNELS_3D });
  const anim = read(legacy + 'core/anim.ts');
  evaluate(anim.slice(anim.indexOf('PM.allProps ='), anim.indexOf('PM.findProp =')), [], {
    PM, isProperty: p => p && typeof p === 'object' && Array.isArray(p.kf),
    canAnimateContent: () => true, contentLabel: key => key, structuredProperties: () => [],
    sceneProperties: schema.sceneProperties,
  });
  const harness = read(legacy + 'assistant/harness.ts');
  const code = harness.slice(harness.indexOf("  if (request.tool === 'get_3d_scene')"), harness.indexOf("  if (request.tool === 'get_project_state')"));
  function digest(args = {}) {
    for (const key of Object.keys(project)) project[key] = canonical(project[key]);
    const { run } = evaluate('function run(){' + code + '}', ['run'], {
      PM, request: { tool: 'get_3d_scene', arguments: args }, ...layers,
      currentRevision: () => project.revision, refreshLiveTransaction() {}, toolText: value => ({ type: 'text', text: JSON.stringify(value) }),
    });
    return JSON.parse(run().content[0].text);
  }
  const empty = { project: structuredClone(project), arguments: {}, result: digest() };
  const omit = (object, keys) => Object.fromEntries(Object.entries(object).filter(([key]) => !keys.includes(key)));
  const scene = schema.parseScene({ objects: [{ id: 'object', source: { primitive: 'box' } }], lights: [{ id: 'light', type: 'point' }] });
  const hidden = ['id', 'name', 'parent', 'p'];
  const roles = {
    object: { object: omit(scene.objects[0], hidden) },
    light: { light: { ...omit(scene.lights[0], hidden), p: omit(scene.lights[0].p, ['x', 'y', 'z', 'visible']) } },
    camera: { camera: omit(scene.camera, hidden), environment: scene.environment },
  };
  for (const [role, data] of Object.entries(roles)) {
    const layer = PM.mkLayer('extension', { name: 'Synthetic ' + role, d: { definition: 'powermove.3d.' + role, data } });
    layers.initializeLayer3D(layer);
    project.layers.push(layer);
  }
  const args = { target: project.layers[0].id };
  return [empty, { project: structuredClone(project), arguments: args, result: digest(args) }];
}
